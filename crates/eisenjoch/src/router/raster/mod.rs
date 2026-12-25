//! Raster router: per-sink A* steered by Gupta-Sproull tile corridors,
//! iterated with congestion feedback, rip-up and an A* cleanup stage.

mod census;
mod corridor;
mod exclusive;
mod inloop;
mod overuse;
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
use overuse::route_nets_overuse;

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
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag switches one stage on its own, and callers set them by name"
)]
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
    /// Per-sink A* pop budget; `None` uses the kernel default. A flat cap stops
    /// doomed sinks from dominating total pops at the cost of late finds.
    pub sink_visit_limit: Option<usize>,
    /// Pop budget for the per-iteration cleanup A*; `None` keeps the derived default.
    pub cleanup_visit_limit: Option<usize>,
    /// Pop budget for the exclusive finisher's per-sink A*. `None` uses the
    /// derived default, which scales with the square of the distance to the tree;
    /// the flat negotiation cap starves the finisher's long sinks.
    pub finish_visit_limit: Option<usize>,
    /// Base of the finisher's per-net wall-clock budget (plus 10ms per sink).
    /// `None` removes it, leaving `finish_visit_limit` as the only bound.
    pub finish_net_deadline: Option<Duration>,
    /// Drop the per-iteration cleanup stage. Also rips up partial trees at the
    /// gate, since they are preserved only for cleanup A* to extend.
    pub skip_cleanup: bool,
    /// Run the scoped rip-up sweep on every failed net at the end of each
    /// pass, and restrict the cleanup stage to const and global nets.
    pub inloop_ripup: bool,
    /// PathFinder-style negotiation: wires may be over-subscribed within a
    /// pass, priced by present and historical over-use, and plans commit only
    /// once no wire is shared. Lets displacement chain, which exclusive binding
    /// cannot.
    pub overuse: bool,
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
            finish_visit_limit: None,
            finish_net_deadline: Some(NET_DEADLINE_BASE),
            skip_cleanup: false,
            inloop_ripup: false,
            overuse: false,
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
        if cfg.overuse {
            route_nets_overuse(ctx, cfg, scope)
        } else {
            route_nets_exclusive(ctx, cfg, scope)
        }
    }
}
