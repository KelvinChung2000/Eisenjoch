//! Raster router: per-sink A* steered by Gupta-Sproull tile corridors,
//! iterated with congestion feedback, rip-up and an A* cleanup stage.

mod census;
mod corridor;
mod exclusive;
mod ripup;
mod route_net;
mod segment;

use std::time::{Duration, Instant};

use rustc_hash::FxHashSet;

use super::net::{collect_sink_wires, net_fully_routed};
use super::scope::RouteScope;
use super::RouterError;
use crate::chipdb::{ChipDb, PipId, WireId};
use crate::context::Context;
use crate::netlist::NetId;
use exclusive::route_nets_exclusive;

const PROGRESS_EVERY_NETS: usize = 5000;

const NET_DEADLINE_BASE: Duration = Duration::from_secs(2);
const NET_DEADLINE_PER_SINK_MS: u64 = 10;

fn needs_routing(ctx: &Context, net: NetId) -> bool {
    let n = ctx.net(net);
    n.is_alive() && n.has_driver() && n.num_users() > 0 && !net_fully_routed(ctx, net)
}

/// The sink wires of a net of the scope, all of which [`RasterRouter`] checked first.
fn sink_wires(ctx: &Context, net: NetId) -> Vec<WireId> {
    collect_sink_wires(ctx, net).expect("RasterRouter::route_scope checked every sink wire")
}

/// The driver and sink pin wires of the live, driven nets of `nets`.
fn pin_wires(ctx: &Context, nets: &[NetId]) -> Vec<(WireId, NetId)> {
    let mut wires = Vec::new();
    for &net in nets {
        let n = ctx.net(net);
        if !n.is_alive() || !n.has_driver() {
            continue;
        }
        let users = n.users().iter().copied().filter(|user| user.is_valid());
        let pins = n.driver_cell_port().into_iter().chain(users);
        wires.extend(pins.filter_map(|pin| Some((ctx.cell_pin_wire(pin).ok()?, net))));
    }
    wires
}

fn tile_distance((ax, ay): (i32, i32), (bx, by): (i32, i32)) -> i32 {
    (ax - bx).abs() + (ay - by).abs()
}

fn wire_distance(chipdb: &ChipDb, a: WireId, b: WireId) -> i32 {
    tile_distance(chipdb.tile_xy(a.tile()), chipdb.tile_xy(b.tile()))
}

/// Nearest to `source` first. Sinks at one distance keep their order.
fn sort_by_distance(chipdb: &ChipDb, source: WireId, sinks: &mut [WireId]) {
    sinks.sort_by_key(|&sink| wire_distance(chipdb, source, sink));
}

/// Adds the path to `sink` to `tree` wire by wire. A bulk insert reserves space, which changes
/// the order a search takes its sources in and so how it breaks ties.
fn add_path(chipdb: &ChipDb, tree: &mut FxHashSet<WireId>, pips: &[PipId], sink: WireId) {
    for &pip in pips {
        tree.insert(chipdb.pip_dst_wire(pip));
    }
    tree.insert(sink);
}

/// When to stop routing a net of `sinks` sinks. Stops a high-fanout net from taking a whole pass,
/// and makes the outcome depend on the load of the machine.
fn net_deadline(base: Duration, sinks: usize) -> Instant {
    Instant::now() + base + Duration::from_millis(sinks as u64 * NET_DEADLINE_PER_SINK_MS)
}

#[derive(Debug, Clone)]
pub struct RasterRouterCfg {
    pub max_iterations: usize,
    pub initial_cong_weight: f32,
    pub cong_growth: f32,
    pub filter_radius: f32,
    /// Tiles added around each net's bbox for A* pruning; 0 searches the whole chip.
    pub bbox_margin: i32,
    /// Grow each net nearest-sink first, searching inside a rasterized
    /// corridor per sink instead of bbox-pruned A*.
    pub use_corridor: bool,
    /// Pop budget for the per-sink A*; `None` uses the derived default, which scales with the
    /// square of the distance to the tree. A flat cap starves the long sinks.
    pub sink_visit_limit: Option<usize>,
    /// Pop budget for the per-iteration cleanup A*; `None` keeps the derived default.
    pub cleanup_visit_limit: Option<usize>,
    /// Base of the per-net wall-clock budget (plus 10ms per sink). `None` removes it,
    /// leaving `sink_visit_limit` as the only bound.
    pub net_deadline: Option<Duration>,
    pub verbose: bool,
}

impl Default for RasterRouterCfg {
    fn default() -> Self {
        Self {
            max_iterations: 3,
            initial_cong_weight: 0.05,
            cong_growth: 1.1,
            filter_radius: 1.0,
            bbox_margin: 8,
            use_corridor: false,
            sink_visit_limit: None,
            cleanup_visit_limit: None,
            net_deadline: Some(NET_DEADLINE_BASE),
            verbose: false,
        }
    }
}

pub struct RasterRouter;

impl super::Router for RasterRouter {
    type Config = RasterRouterCfg;

    fn route_scope(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        scope: &RouteScope,
    ) -> Result<(), RouterError> {
        for &net in scope.nets() {
            collect_sink_wires(ctx, net)?;
        }
        route_nets_exclusive(ctx, cfg, scope)
    }
}
