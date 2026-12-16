use std::collections::VecDeque;

use rustc_hash::FxHashSet;

use super::lut_buffer::{LutBuffer, Splice};
use super::{connection_delay, inputs, nearest_bels, PS_PER_NS};
use crate::common::DelayT;
use crate::context::Context;
use crate::netlist::CellPin;
use crate::placer::PlacerError;
use crate::sta::{
    InterconnectModel, InterconnectStage, NetSink, PlacedEstimate, StaSession, StaSessionError,
    NOTIONAL_CLASSLESS_PIPS,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldBufferCfg {
    /// Violations up to this size are left to the router, whose detours need no LUT.
    pub detour_limit_ps: DelayT,
}

impl Default for HoldBufferCfg {
    fn default() -> Self {
        Self {
            detour_limit_ps: 250,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HoldBufferStats {
    pub buffers: usize,
    /// Endpoints beyond the limit that no buffer could help within setup slack.
    pub unfixed_endpoints: usize,
}

/// A connection that a buffer may slow down.
struct Cut {
    sink: CellPin,
    /// `None` when no setup path crosses the connection.
    setup_slack_ps: Option<DelayT>,
    /// Every endpoint behind the connection, whose setup slack a buffer spends.
    reaches: Vec<CellPin>,
}

/// Where to cut the paths into one failing endpoint, nearest the endpoint first.
struct Violation {
    slack_ns: f64,
    into_endpoint: NetSink,
    cuts: Vec<Cut>,
}

/// Buffer each connection that fails hold by more than `cfg.detour_limit_ps`, one LUT at a
/// time within its setup slack, until the router's detours can do the rest. Times the
/// placement with the clock skew table. Inserts nothing on a fabric without a LUT buffer.
pub fn insert_hold_buffers(
    ctx: &mut Context,
    cfg: &HoldBufferCfg,
) -> Result<HoldBufferStats, PlacerError> {
    let mut stats = HoldBufferStats::default();
    let Some(lut) = LutBuffer::of(ctx) else {
        return Ok(stats);
    };
    ctx.ensure_bel_buckets();
    let model = InterconnectModel::new(ctx, NOTIONAL_CLASSLESS_PIPS, PlacedEstimate::ExactSearch)
        .map_err(StaSessionError::from)?;
    loop {
        let session = StaSession::build(ctx, model.clone(), InterconnectStage::Placed)?
            .with_clock_skew(ctx)?;
        let violations = violations(ctx, &session, cfg)?;
        stats.unfixed_endpoints = violations.len();
        let mut slowed: FxHashSet<CellPin> = FxHashSet::default();
        let mut inserted = 0;
        for violation in &violations {
            for cut in &violation.cuts {
                if cut.reaches.iter().any(|endpoint| slowed.contains(endpoint)) {
                    break;
                }
                if buffer(ctx, &lut, &model, cut)? {
                    slowed.extend(&cut.reaches);
                    inserted += 1;
                    break;
                }
            }
        }
        if inserted == 0 {
            return Ok(stats);
        }
        stats.buffers += inserted;
        ctx.offer_live(crate::live::LiveProgress::bound(
            "hold buffers",
            Some(stats.buffers),
        ))?;
    }
}

/// The endpoints that fail hold beyond the limit, worst first.
fn violations(
    ctx: &Context,
    session: &StaSession,
    cfg: &HoldBufferCfg,
) -> Result<Vec<Violation>, PlacerError> {
    let limit_ns = -f64::from(cfg.detour_limit_ps) / PS_PER_NS;
    let mut violations = Vec::new();
    for (net, info) in ctx.design.iter_alive_nets() {
        for user in session.timed_users(net)? {
            let endpoint = info.users()[user as usize];
            let slack_ns = session
                .sta()
                .endpoint_slack(endpoint)
                .and_then(|slack| slack.hold_ns);
            if let Some(slack_ns) = slack_ns.filter(|&slack| slack < limit_ns) {
                let into_endpoint = NetSink { net, user };
                violations.push(Violation {
                    slack_ns,
                    into_endpoint,
                    cuts: cuts(ctx, session, into_endpoint, limit_ns)?,
                });
            }
        }
    }
    violations.sort_by(|a, b| {
        a.slack_ns
            .total_cmp(&b.slack_ns)
            .then(a.into_endpoint.cmp(&b.into_endpoint))
    });
    Ok(violations)
}

/// The connection into an endpoint, then those ahead of it that fail hold beyond the limit.
fn cuts(
    ctx: &Context,
    session: &StaSession,
    into_endpoint: NetSink,
    limit_ns: f64,
) -> Result<Vec<Cut>, PlacerError> {
    let design = &ctx.design;
    let mut cuts = Vec::new();
    let mut seen = FxHashSet::default();
    let mut pending = VecDeque::from([into_endpoint]);
    while let Some(sink) = pending.pop_front() {
        let timing = session.sink_timing(sink)?;
        let fails = timing.hold_slack_ns().is_some_and(|slack| slack < limit_ns);
        if !fails || !seen.insert(sink) {
            continue;
        }
        let pin = design.net(sink.net).users()[sink.user as usize];
        let driver = design
            .net(sink.net)
            .driver()
            .expect("a timed connection has a driver");
        let cluster = design.cell(driver.cell).cluster;
        if cluster.is_none() || cluster != design.cell(pin.cell).cluster {
            cuts.push(Cut {
                sink: pin,
                setup_slack_ps: timing
                    .setup_slack_ns()
                    .map(|slack| (slack * PS_PER_NS).floor() as DelayT),
                reaches: endpoints_behind(ctx, session, pin),
            });
        }
        pending.extend(inputs(ctx, session, driver)?);
    }
    Ok(cuts)
}

fn endpoints_behind(ctx: &Context, session: &StaSession, sink: CellPin) -> Vec<CellPin> {
    let design = &ctx.design;
    let mut endpoints = Vec::new();
    let mut seen = FxHashSet::from_iter([sink]);
    let mut pending = vec![sink];
    while let Some(pin) = pending.pop() {
        if session.sta().endpoint_slack(pin).is_some() {
            endpoints.push(pin);
            continue;
        }
        let driven = design
            .cell(pin.cell)
            .ports()
            .values()
            .filter(|data| data.user_idx().is_none())
            .filter_map(|data| data.net());
        for net in driven {
            let users = design.net(net).users().iter().copied();
            pending.extend(users.filter(|user| user.is_valid() && seen.insert(*user)));
        }
    }
    endpoints
}

/// Buffer `cut` on the nearest BEL that leaves every tile it touches legal. False, with the
/// design unchanged, when there is none or the buffer would spend more than the setup slack.
fn buffer(
    ctx: &mut Context,
    lut: &LutBuffer,
    model: &InterconnectModel,
    cut: &Cut,
) -> Result<bool, PlacerError> {
    let Some(direct) = connection_delay(ctx, model, cut.sink)? else {
        return Ok(false);
    };
    let splice = lut.splice(ctx, cut.sink);
    if place(ctx, lut, &splice, cut.sink) {
        let ahead = connection_delay(ctx, model, lut.input_pin(&splice))?;
        let behind = connection_delay(ctx, model, cut.sink)?;
        if let (Some(ahead), Some(behind)) = (ahead, behind) {
            let through = ahead + lut.delay + behind;
            let fits_setup = cut
                .setup_slack_ps
                .is_none_or(|slack| through.late_ps - direct.late_ps <= slack);
            if through.early_ps > direct.early_ps && fits_setup {
                return Ok(true);
            }
        }
    }
    splice.undo(ctx);
    Ok(false)
}

fn place(ctx: &mut Context, lut: &LutBuffer, splice: &Splice, sink: CellPin) -> bool {
    let placed = |ctx: &Context, pin: CellPin| {
        let bel = ctx.design.cell(pin.cell).bel;
        bel.expect("a timed cell is placed")
    };
    let driver = ctx.design.net(splice.source_net).driver();
    let ends = [
        placed(ctx, driver.expect("a timed net has a driver")),
        placed(ctx, sink),
    ];
    let region = ctx.design.cell(splice.cell).region;
    let bels = ctx.bels_valid_for_cell_type(lut.cell_type);
    let centre = ctx.chipdb().bel_loc(ends[1]);
    for bel in nearest_bels(ctx.bucket_grid(&bels), centre) {
        let allowed = region.is_none_or(|region| ctx.is_bel_in_region(bel, region));
        if !allowed || !ctx.bel(bel).is_available() {
            continue;
        }
        splice.bind(ctx, bel);
        let ends_legal = ends.iter().all(|&end| ctx.is_bel_location_valid(end));
        if ends_legal && ctx.is_bel_location_valid(bel) {
            return true;
        }
        ctx.unbind_bel(bel);
        if !ends_legal && ends.iter().all(|end| end.tile() != bel.tile()) {
            return false;
        }
    }
    false
}
