use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use super::{connection_delay, nearest_bels, remove_added, unused_name, PS_PER_NS};
use crate::chipdb::{BelId, Loc};
use crate::common::{DelayT, IdString, PlaceStrength};
use crate::context::{Context, LutPorts, LUT_CELL_TYPE, XILINX_UARCH};
use crate::live::LiveProgress;
use crate::netlist::{CellId, CellPin, NetId};
use crate::packer::helpers::{connect_port, disconnect_port};
use crate::placer::PlacerError;
use crate::sta::{
    InterconnectModel, InterconnectStage, NetSink, PlacedEstimate, SlackSummary, StaSession,
    StaSessionError, NOTIONAL_CLASSLESS_PIPS,
};

/// Slack within this of the worst puts a connection on a worst path.
const WORST_PATH_TOLERANCE_NS: f64 = 1e-6;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupOptCfg {
    /// BELs tried around the critical driver, the critical sink and half way between them.
    pub bels_per_centre: usize,
}

impl Default for SetupOptCfg {
    fn default() -> Self {
        Self {
            bels_per_centre: 16,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SetupOptStats {
    pub before: SlackSummary,
    pub after: SlackSummary,
    pub moves: usize,
    pub replicas: usize,
}

/// A connection of a cell under optimisation, as the session last timed it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Connection {
    sink: CellPin,
    late_ps: DelayT,
    slack_ps: DelayT,
}

/// The timed connections whose delay changes when one cell moves.
#[derive(Debug, Default)]
pub(crate) struct Surroundings {
    /// Into pins that continue to an output of the cell.
    through: Vec<Connection>,
    /// Into pins that end a path, as a register's D.
    ending: Vec<Connection>,
    leaving: Vec<Connection>,
}

/// Cells swapped onto each other's BELs, or one moved onto a free BEL.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Move {
    pub(crate) cell: CellId,
    pub(crate) from: BelId,
    pub(crate) to: BelId,
    pub(crate) displaced: Option<CellId>,
}

pub(crate) struct SetupOpt<'a> {
    pub(crate) ctx: &'a mut Context,
    pub(crate) cfg: SetupOptCfg,
    pub(crate) model: InterconnectModel,
    pub(crate) session: StaSession,
    pub(crate) replicable: Replicable,
}

/// Raise the worst setup slack of a legal placement until setup is met or nothing helps. Each
/// step moves a cell of a worst path, or gives its critical sink a replica of the driver,
/// and is kept only when STA with the clock skew table shows better slack.
pub fn optimise_setup(ctx: &mut Context, cfg: &SetupOptCfg) -> Result<SetupOptStats, PlacerError> {
    ctx.ensure_bel_buckets();
    let model = InterconnectModel::new(ctx, NOTIONAL_CLASSLESS_PIPS, PlacedEstimate::ExactSearch)
        .map_err(StaSessionError::from)?;
    let session = timed(ctx, &model)?;
    let before = session.setup_summary();
    let mut opt = SetupOpt {
        replicable: Replicable::of(ctx),
        ctx,
        cfg: *cfg,
        model,
        session,
    };
    let (mut moves, mut replicas) = (0, 0);
    while !opt.session.setup_summary().is_met() {
        let worst = opt.worst_sinks()?;
        let moved = opt.move_cells_of(&worst)?;
        moves += moved;
        if moved == 0 {
            if !opt.replicate_driver_of(&worst)? {
                break;
            }
            replicas += 1;
        }
        opt.ctx
            .offer_live(LiveProgress::bound("setup", Some(moves + replicas)))?;
    }
    Ok(SetupOptStats {
        before,
        after: opt.session.setup_summary(),
        moves,
        replicas,
    })
}

pub(crate) fn timed(
    ctx: &Context,
    model: &InterconnectModel,
) -> Result<StaSession, StaSessionError> {
    StaSession::build(ctx, model.clone(), InterconnectStage::Placed)?.with_clock_skew(ctx)
}

impl SetupOpt<'_> {
    /// The sinks of the connections on the worst paths, in net order.
    pub(crate) fn worst_sinks(&self) -> Result<Vec<CellPin>, PlacerError> {
        let limit = self.session.setup_summary().wns_ns + WORST_PATH_TOLERANCE_NS;
        let mut worst = Vec::new();
        for (net, _) in self.ctx.design.iter_alive_nets() {
            for user in self.session.timed_users(net)? {
                let sink = NetSink { net, user };
                let slack = self.session.sink_timing(sink)?.setup_slack_ns();
                if slack.is_some_and(|slack| slack <= limit) {
                    worst.push(self.pin(sink));
                }
            }
        }
        Ok(worst)
    }

    fn pin(&self, sink: NetSink) -> CellPin {
        self.ctx.design.net(sink.net).users()[sink.user as usize]
    }

    fn net(&self, pin: CellPin) -> NetId {
        let net = self.ctx.design.cell(pin.cell).port_net(pin.port);
        net.expect("a timed sink has a net")
    }

    pub(crate) fn driver(&self, sink: CellPin) -> CellPin {
        let driver = self.ctx.design.net(self.net(sink)).driver();
        driver.expect("a timed net has a driver")
    }

    /// Try every movable cell on `worst` once; returns how many moves were kept.
    fn move_cells_of(&mut self, worst: &[CellPin]) -> Result<usize, PlacerError> {
        let mut seen = FxHashSet::default();
        let mut kept = 0;
        for &sink in worst {
            for cell in [self.driver(sink).cell, sink.cell] {
                if seen.insert(cell) && is_movable(self.ctx, cell) && self.improve(cell, worst)? {
                    kept += 1;
                }
            }
        }
        Ok(kept)
    }

    /// Move `cell` to the BEL with the best estimated slack, if STA agrees that it helps.
    fn improve(&mut self, cell: CellId, worst: &[CellPin]) -> Result<bool, PlacerError> {
        let around = self.surroundings(cell)?;
        let centres = self.centres(cell, worst);
        let Some(best) = self.best_move(cell, &around, &centres)? else {
            return Ok(false);
        };
        let before = self.session.setup_summary();
        best.apply(self.ctx);
        self.retime(best)?;
        if self.session.setup_summary().improves_on(before) {
            return Ok(true);
        }
        best.undo(self.ctx);
        self.retime(best)?;
        Ok(false)
    }

    pub(crate) fn retime(&mut self, change: Move) -> Result<(), PlacerError> {
        let cells: Vec<CellId> = std::iter::once(change.cell)
            .chain(change.displaced)
            .collect();
        self.session
            .update_cells(self.ctx, InterconnectStage::Placed, &cells)?;
        if cells.iter().any(|&cell| self.is_register(cell)) {
            self.session.update_clock_skew(self.ctx)?;
        }
        Ok(())
    }

    fn is_register(&self, cell: CellId) -> bool {
        let mut ports = self.ctx.design.cell(cell).ports().keys();
        let sta = self.session.sta();
        ports.any(|&port| sta.endpoint_slack(CellPin::new(cell, port)).is_some())
    }

    fn connection(&self, sink: NetSink) -> Result<Option<Connection>, PlacerError> {
        let slack = self.session.sink_timing(sink)?.setup_slack_ns();
        let late_ps = self.session.connection_delay(sink)?.late_ps;
        Ok(slack.map(|slack_ns| Connection {
            sink: self.pin(sink),
            late_ps,
            slack_ps: (slack_ns * PS_PER_NS).round() as DelayT,
        }))
    }

    pub(crate) fn surroundings(&self, cell: CellId) -> Result<Surroundings, PlacerError> {
        let mut around = Surroundings::default();
        for (&port, data) in self.ctx.design.cell(cell).ports() {
            let Some(net) = data.net() else {
                continue;
            };
            let pin = CellPin::new(cell, port);
            let timed_users = self.session.timed_users(net)?;
            let Some(user) = data.user_idx() else {
                for user in timed_users {
                    let connection = self.connection(NetSink { net, user })?;
                    around.leaving.extend(connection);
                }
                continue;
            };
            if timed_users.contains(&user) {
                let connection = self.connection(NetSink { net, user })?;
                match self.session.sta().endpoint_slack(pin) {
                    Some(_) => around.ending.extend(connection),
                    None => around.through.extend(connection),
                }
            }
        }
        Ok(around)
    }

    /// The critical drivers and sinks next to `cell`, then the points half way between.
    pub(crate) fn centres(&self, cell: CellId, worst: &[CellPin]) -> Vec<Loc> {
        let loc = |cell| self.ctx.cell_loc(cell).expect("a timed cell is placed");
        let (mut ahead, mut behind) = (Vec::new(), Vec::new());
        for &sink in worst {
            let (driver, user) = (self.driver(sink).cell, sink.cell);
            if user == cell {
                ahead.push(loc(driver));
            }
            if driver == cell {
                behind.push(loc(user));
            }
        }
        let mut centres: Vec<Loc> = Vec::new();
        for &a in &ahead {
            for &b in &behind {
                centres.push(Loc::new(
                    i32::midpoint(a.x, b.x),
                    i32::midpoint(a.y, b.y),
                    0,
                ));
            }
        }
        centres.extend(ahead.into_iter().chain(behind));
        let mut seen = FxHashSet::default();
        centres.retain(|centre| seen.insert((centre.x, centre.y)));
        centres
    }

    /// The legal move of `cell` near `centres` that raises its estimated slack the most.
    fn best_move(
        &mut self,
        cell: CellId,
        around: &Surroundings,
        centres: &[Loc],
    ) -> Result<Option<Move>, PlacerError> {
        let mut best = None;
        let mut best_slack_ps = around.slack_ps();
        let movable = |to| Move::new(self.ctx, cell, to).is_some();
        for to in self.candidates(cell, centres, movable) {
            let change = Move::new(self.ctx, cell, to).expect("every candidate is a legal target");
            if !change.apply_if_legal(self.ctx) {
                continue;
            }
            let estimate = around.estimated_slack_ps(self.ctx, &self.model, cell)?;
            change.undo(self.ctx);
            if let Some(slack_ps) = estimate.filter(|&slack_ps| slack_ps > best_slack_ps) {
                best_slack_ps = slack_ps;
                best = Some(change);
            }
        }
        Ok(best)
    }

    /// The BELs nearest each of `centres` that `cell` may take and `usable` accepts.
    pub(crate) fn candidates(
        &self,
        cell: CellId,
        centres: &[Loc],
        usable: impl Fn(BelId) -> bool,
    ) -> Vec<BelId> {
        let info = self.ctx.design.cell(cell);
        let bels = self.ctx.bels_valid_for_cell_type(info.cell_type);
        let grid = self.ctx.bucket_grid(&bels);
        let allowed = |&bel: &BelId| {
            info.region
                .is_none_or(|region| self.ctx.is_bel_in_region(bel, region))
        };
        let mut seen = FxHashSet::default();
        centres
            .iter()
            .flat_map(|&centre| {
                nearest_bels(grid, centre)
                    .filter(|bel| allowed(bel) && usable(*bel))
                    .take(self.cfg.bels_per_centre)
            })
            .filter(|&bel| seen.insert(bel))
            .collect()
    }

    /// Give one sink on `worst` a replica of its driver near it, where STA shows that helps.
    fn replicate_driver_of(&mut self, worst: &[CellPin]) -> Result<bool, PlacerError> {
        for &sink in worst {
            let driver = self.driver(sink);
            let timed_users = self.session.timed_users(self.net(sink))?;
            if timed_users.len() < 2 || !self.replicable.allows(self.ctx, driver) {
                continue;
            }
            let mut around = self.surroundings(driver.cell)?;
            around.leaving.retain(|leaving| leaving.sink == sink);
            let centres = self.centres(driver.cell, worst);
            let replica = Replica::split_off(self.ctx, driver, sink);
            if self.place_replica(&replica, &around, &centres)? {
                let before = self.session.setup_summary();
                self.session = timed(self.ctx, &self.model)?;
                if self.session.setup_summary().improves_on(before) {
                    return Ok(true);
                }
            }
            replica.undo(self.ctx);
            self.session = timed(self.ctx, &self.model)?;
        }
        Ok(false)
    }

    /// Bind `replica` to the free BEL with the best estimated slack over its original's.
    fn place_replica(
        &mut self,
        replica: &Replica,
        around: &Surroundings,
        centres: &[Loc],
    ) -> Result<bool, PlacerError> {
        let [original, sink] =
            [replica.original, replica.sink].map(|pin| placed_bel(self.ctx, pin.cell));
        let mut best = None;
        let mut best_slack_ps = around.slack_ps();
        let free = |bel| self.ctx.bel(bel).is_available();
        for bel in self.candidates(replica.cell, centres, free) {
            bind(self.ctx, bel, replica.cell);
            let touched = [bel, original, sink];
            let legal = touched
                .iter()
                .all(|&bel| self.ctx.is_bel_location_valid(bel));
            let estimate = match legal {
                true => around.estimated_slack_ps(self.ctx, &self.model, replica.cell)?,
                false => None,
            };
            self.ctx.unbind_bel(bel);
            if let Some(slack_ps) = estimate.filter(|&slack_ps| slack_ps > best_slack_ps) {
                best_slack_ps = slack_ps;
                best = Some(bel);
            }
        }
        if let Some(bel) = best {
            bind(self.ctx, bel, replica.cell);
        }
        Ok(best.is_some())
    }
}

impl Surroundings {
    /// The worst slack of any path that touches the cell.
    pub(crate) fn slack_ps(&self) -> DelayT {
        self.worst_slack_ps(|connection| connection.late_ps)
    }

    /// The same with `cell` where it is bound now, or `None` when a pin has no path there.
    /// `cell` may stand for another cell with the same ports, as a replica does.
    pub(crate) fn estimated_slack_ps(
        &self,
        ctx: &Context,
        model: &InterconnectModel,
        cell: CellId,
    ) -> Result<Option<DelayT>, PlacerError> {
        let into_cell = |connection: &Connection| CellPin::new(cell, connection.sink.port);
        let into = self.through.iter().chain(&self.ending);
        let sinks: Vec<(CellPin, CellPin)> = into
            .map(|connection| (connection.sink, into_cell(connection)))
            .chain(
                self.leaving
                    .iter()
                    .map(|leaving| (leaving.sink, leaving.sink)),
            )
            .collect();
        let late_ps = sinks
            .into_par_iter()
            .map(|(sink, now)| {
                let delay = connection_delay(ctx, model, now)?;
                Ok(delay.map(|delay| (sink, delay.late_ps)))
            })
            .collect::<Result<Vec<_>, PlacerError>>()?;
        let Some(late_ps) = late_ps.into_iter().collect::<Option<FxHashMap<_, _>>>() else {
            return Ok(None);
        };
        Ok(Some(
            self.worst_slack_ps(|connection| late_ps[&connection.sink]),
        ))
    }

    /// A path through two connections has at least the slack of the better one, less what
    /// both connections gain in delay.
    fn worst_slack_ps(&self, late_ps: impl Fn(&Connection) -> DelayT) -> DelayT {
        let added = |connection: &Connection| late_ps(connection) - connection.late_ps;
        let alone = |connection: &Connection| connection.slack_ps - added(connection);
        let leaving_alone = match self.through.is_empty() {
            true => &self.leaving[..],
            false => &[],
        };
        let ends = self.ending.iter().chain(leaving_alone).map(alone);
        let through = self.through.iter().flat_map(|into| {
            self.leaving
                .iter()
                .map(move |out| into.slack_ps.max(out.slack_ps) - added(into) - added(out))
        });
        ends.chain(through).min().unwrap_or(DelayT::MAX)
    }
}

impl Move {
    /// `None` when `to` holds `cell` or a cell that may not move.
    pub(crate) fn new(ctx: &Context, cell: CellId, to: BelId) -> Option<Self> {
        let from = placed_bel(ctx, cell);
        let displaced = ctx.conflicting_bel_cell(to);
        let frees_target = displaced.is_none_or(|other| {
            let other_type = ctx.design.cell(other).cell_type;
            let region = ctx.design.cell(other).region;
            is_movable(ctx, other)
                && ctx.bel(from).is_valid_for_cell_type(other_type)
                && region.is_none_or(|region| ctx.is_bel_in_region(from, region))
        });
        (from != to && frees_target).then_some(Self {
            cell,
            from,
            to,
            displaced,
        })
    }

    pub(crate) fn apply(self, ctx: &mut Context) {
        self.exchange(ctx, self.from, self.to);
    }

    pub(crate) fn undo(self, ctx: &mut Context) {
        self.exchange(ctx, self.to, self.from);
    }

    fn exchange(self, ctx: &mut Context, from: BelId, to: BelId) {
        let strength = ctx.design.cell(self.cell).bel_strength;
        ctx.unbind_bel(from);
        if let Some(other) = self.displaced {
            let other_strength = ctx.design.cell(other).bel_strength;
            ctx.unbind_bel(to);
            assert!(ctx.bind_bel(from, other, other_strength), "{from} is free");
        }
        assert!(ctx.bind_bel(to, self.cell, strength), "{to} is free");
    }

    /// Apply the move, or leave the placement unchanged when a tile would become illegal.
    pub(crate) fn apply_if_legal(self, ctx: &mut Context) -> bool {
        self.apply(ctx);
        let legal = [self.from, self.to]
            .iter()
            .all(|&bel| ctx.is_bel_location_valid(bel));
        if !legal {
            self.undo(ctx);
        }
        legal
    }
}

fn placed_bel(ctx: &Context, cell: CellId) -> BelId {
    ctx.design.cell(cell).bel.expect("a timed cell is placed")
}

fn bind(ctx: &mut Context, bel: BelId, cell: CellId) {
    assert!(
        ctx.bind_bel(bel, cell, PlaceStrength::Weak),
        "{bel} is free"
    );
}

pub(crate) fn is_movable(ctx: &Context, cell: CellId) -> bool {
    let cell = ctx.design.cell(cell);
    cell.cluster.is_none() && cell.bel.is_some() && cell.bel_strength <= PlaceStrength::Strong
}

/// The cell types a copy of which computes the same output from the same inputs.
pub(crate) struct Replicable {
    types: Vec<IdString>,
    lut_ports: Option<LutPorts>,
}

impl Replicable {
    pub(crate) fn of(ctx: &Context) -> Self {
        let types: &[&str] = match ctx.chipdb().uarch() {
            XILINX_UARCH => &[LUT_CELL_TYPE, "SLICE_FFX"],
            "example" => &["LUT4", "DFF"],
            _ => &[],
        };
        Self {
            types: types.iter().map(|&name| ctx.id(name)).collect(),
            lut_ports: LutPorts::of(ctx),
        }
    }

    fn allows(&self, ctx: &Context, driver: CellPin) -> bool {
        let cell = ctx.design.cell(driver.cell);
        let writes = |ports: &LutPorts| ports.uses_write_port(ctx, driver.cell);
        let driven = cell
            .ports()
            .values()
            .filter(|data| data.net().is_some() && data.user_idx().is_none());
        cell.cluster.is_none()
            && self.types.contains(&cell.cell_type)
            && !self.lut_ports.as_ref().is_some_and(writes)
            && driven.count() == 1
    }
}

/// A copy of a cell that drives one of its sinks.
struct Replica {
    cell: CellId,
    original: CellPin,
    sink: CellPin,
}

impl Replica {
    /// Copy the cell of `original`, unplaced, and let the copy drive `sink`.
    fn split_off(ctx: &mut Context, original: CellPin, sink: CellPin) -> Self {
        let source = ctx.design.cell(original.cell);
        let (cell_type, region) = (source.cell_type, source.region);
        let (params, attrs) = (source.params.clone(), source.attrs.clone());
        let ports: Vec<_> = source
            .ports()
            .iter()
            .map(|(&port, data)| (port, data.port_type(), data.net()))
            .collect();
        let stem = format!("$replica${}", ctx.name_of(source.name));
        let name = unused_name(ctx, &stem);
        let cell = ctx.design.add_cell(name, cell_type);
        let output = ctx.design.add_net(name);
        let mut editor = ctx.design.cell_edit(cell);
        editor.set_region(region);
        for (key, value) in params {
            editor.set_param(key, value);
        }
        for (key, value) in attrs {
            editor.set_attr(key, value);
        }
        for &(port, port_type, _) in &ports {
            editor.add_port(port, port_type);
        }
        for (port, _, net) in ports {
            let net = match port == original.port {
                true => Some(output),
                false => net,
            };
            if let Some(net) = net {
                connect_port(ctx, cell, port, net);
            }
        }
        disconnect_port(ctx, sink.cell, sink.port);
        connect_port(ctx, sink.cell, sink.port, output);
        Self {
            cell,
            original,
            sink,
        }
    }

    fn undo(self, ctx: &mut Context) {
        let net = ctx
            .design
            .cell(self.original.cell)
            .port_net(self.original.port);
        let net = net.expect("the original still drives its net");
        disconnect_port(ctx, self.sink.cell, self.sink.port);
        connect_port(ctx, self.sink.cell, self.sink.port, net);
        remove_added(ctx, self.cell);
    }
}
