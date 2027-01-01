//! Routes with the router2 of a Python-enabled nextpnr-generic, over the fixed placement and
//! the chipdb's routing graph. The generic timing model is for connectivity experiments, not
//! timing signoff.

use super::net::{
    apply_route_plan, collect_sink_wires, commit_error, net_fully_routed, net_tree,
    resolve_source_wire, source_wire_const_value, RoutePlan, SinkRoute,
};
use super::scope::RouteScope;
use super::{Router, RouterError};
use crate::chipdb::{PipId, WireId};
use crate::context::Context;
use crate::netlist::{CellPin, NetId};
use anyhow::{ensure, Context as _, Result};
use std::collections::{BTreeMap, HashSet};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The kind of a pip that joins a net's source to a wire the net may start from. nextpnr sees
/// what is bound only through the graph it gets, which leaves out each pip into a bound wire.
const VIRTUAL_PIP: &str = "virtual";

pub struct NativeRouter2;

#[derive(Debug, Clone)]
pub struct NativeRouter2Cfg {
    /// A nextpnr-generic built with Python support.
    pub binary: PathBuf,
    pub seed: u64,
}

impl Router for NativeRouter2 {
    type Config = NativeRouter2Cfg;

    fn route_scope(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        scope: &RouteScope,
    ) -> Result<(), RouterError> {
        let mut sources: BTreeMap<NetId, WireId> = BTreeMap::new();
        for &net in scope.nets() {
            let sinks = collect_sink_wires(ctx, net)?;
            if let Some(source) = resolve_source_wire(ctx, net)? {
                if !sinks.is_empty() && !net_fully_routed(ctx, net) {
                    sources.insert(net, source);
                }
            }
        }
        if sources.is_empty() {
            return Ok(());
        }
        let routed = run_router2(ctx, cfg, &sources)?;
        for plan in import(ctx, &sources, &routed)? {
            apply_route_plan(ctx, &plan).map_err(|error| commit_error(ctx, plan.net, error))?;
        }
        Ok(())
    }
}

/// What nextpnr-generic printed after routing the nets of `sources`.
fn run_router2(
    ctx: &Context,
    cfg: &NativeRouter2Cfg,
    sources: &BTreeMap<NetId, WireId>,
) -> Result<String> {
    let mut script = tempfile::Builder::new().suffix(".py").tempfile()?;
    script.write_all(include_bytes!("router2.py"))?;
    script.flush()?;
    let mut child = spawn(&cfg.binary, cfg.seed, script.path())?;
    let stdin = child.stdin.take().expect("the child's stdin is piped");
    let written = export(ctx, sources, BufWriter::new(stdin));
    let output = child.wait_with_output()?;
    ensure!(
        output.status.success(),
        "nextpnr-generic exited with {}",
        output.status
    );
    written?;
    Ok(String::from_utf8(output.stdout)?)
}

fn spawn(binary: &Path, seed: u64, script: &Path) -> Result<std::process::Child> {
    Command::new(binary)
        .args(["--router", "router2", "--threads", "1", "--seed"])
        .arg(seed.to_string())
        .arg("--run")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| format!("run {}", binary.display()))
}

fn export(ctx: &Context, sources: &BTreeMap<NetId, WireId>, mut out: impl Write) -> Result<()> {
    let db = ctx.chipdb();
    for w in db.wires() {
        let (x, y) = db.tile_xy(w.tile());
        writeln!(out, "W {w} {x} {y}")?;
    }
    let open = |pip: &PipId| {
        ctx.check_pip_avail(*pip) && ctx.wire_binding(db.pip_dst_wire(*pip)).is_none()
    };
    for pip in db.pips().filter(open) {
        let (x, y) = db.tile_xy(pip.tile());
        let dst = db.pip_dst_wire(pip);
        let delay = ctx.delay_ns(ctx.pip(pip).delay().max_delay())
            + ctx.delay_ns(ctx.wire(dst).delay().max_delay());
        writeln!(
            out,
            "P {pip} {} {dst} {x} {y} {delay}",
            db.pip_src_wire(pip)
        )?;
    }
    for (&net, &source) in sources {
        for wire in other_starts(ctx, net, source) {
            let (x, y) = db.tile_xy(wire.tile());
            let net = net.raw();
            writeln!(
                out,
                "P {VIRTUAL_PIP}:{net}:{wire} {source} {wire} {x} {y} 0"
            )?;
        }
        export_net_terminals(ctx, net, &mut out)?;
    }
    out.flush()?;
    Ok(())
}

/// The wires besides `source` that a route of `net` may start from: those the net holds and,
/// for a constant net, every free wire tied to its value.
fn other_starts(ctx: &Context, net: NetId, source: WireId) -> Vec<WireId> {
    let const_value = source_wire_const_value(ctx, source);
    let tied = ctx.chipdb().wires().filter(|&wire| {
        const_value != 0
            && source_wire_const_value(ctx, wire) == const_value
            && ctx.wire_binding(wire).is_none()
    });
    let mut starts = net_tree(ctx, net, source);
    starts.extend(tied);
    starts.remove(&source);
    let mut starts: Vec<WireId> = starts.into_iter().collect();
    starts.sort_unstable_by_key(|wire| (wire.tile(), wire.index()));
    starts
}

/// The placement is fixed. Only its placed terminals participate in routing.
fn export_net_terminals(ctx: &Context, net: NetId, out: &mut impl Write) -> Result<()> {
    let view = ctx.net(net);
    let driver = view
        .driver_cell_port()
        .expect("a net with a source wire has a driver");
    writeln!(out, "N {}", net.raw())?;
    let sinks = view
        .users()
        .iter()
        .copied()
        .filter(|user| user.is_valid() && ctx.cell(user.cell).bel().is_some());
    export_terminal(ctx, net, driver, true, out)?;
    for sink in sinks {
        export_terminal(ctx, net, sink, false, out)?;
    }
    Ok(())
}

fn export_terminal(
    ctx: &Context,
    net: NetId,
    pin: CellPin,
    drives: bool,
    out: &mut impl Write,
) -> Result<()> {
    let wire = ctx
        .cell_pin_wire(pin)
        .expect("route_scope resolved every terminal's wire");
    let bel = ctx.cell(pin.cell).bel().context("terminal has no BEL")?;
    let loc = bel.loc();
    let record = (
        net.raw(),
        pin.cell.raw(),
        bel.id().to_string(),
        loc.x,
        loc.y,
        loc.z,
        ctx.name_of(pin.port),
        wire.to_string(),
        drives,
    );
    writeln!(out, "T {}", serde_json::to_string(&record)?)?;
    Ok(())
}

/// The routes in nextpnr's output, one plan per net of `sources`.
fn import(
    ctx: &Context,
    sources: &BTreeMap<NetId, WireId>,
    routed: &str,
) -> Result<Vec<RoutePlan>> {
    let db = ctx.chipdb();
    let mut plans: BTreeMap<NetId, RoutePlan> = sources
        .iter()
        .map(|(&net, &source_wire)| {
            let plan = RoutePlan {
                net,
                source_wire,
                sink_routes: Vec::new(),
            };
            (net, plan)
        })
        .collect();
    let mut roots: HashSet<NetId> = HashSet::new();
    for record in routed
        .lines()
        .filter_map(|line| line.strip_prefix("ROUTED_WIRE "))
    {
        let mut fields = record.split_whitespace();
        let raw = fields.next().context("missing net")?.parse()?;
        let net = NetId::from_raw(raw);
        let wire = fields.next().context("missing wire")?;
        let parent = fields.next().context("missing parent")?;
        let plan = plans.get_mut(&net).context("unknown routed net")?;
        if parent == "-" {
            ensure!(
                wire == plan.source_wire.to_string() && roots.insert(net),
                "unexpected route root for net {raw}"
            );
            continue;
        }
        let (tile, index) = parent.split_once(':').context("invalid pip")?;
        if tile == VIRTUAL_PIP {
            continue;
        }
        let pip = PipId::new(tile.parse()?, index.parse()?);
        ensure!(
            (0..db.num_tiles()).contains(&pip.tile())
                && (0..db.num_pips_in_tile(pip.tile()) as i32).contains(&pip.index()),
            "unknown pip {parent}"
        );
        let dst = db.pip_dst_wire(pip);
        ensure!(wire == dst.to_string(), "PIP {pip} does not drive {wire}");
        plan.sink_routes.push(SinkRoute {
            sink_wire: dst,
            pips: vec![pip],
        });
    }
    ensure!(roots.len() == plans.len(), "missing native route roots");
    Ok(plans.into_values().collect())
}
