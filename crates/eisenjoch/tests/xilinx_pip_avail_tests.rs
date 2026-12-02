//! Himbächel xilinx `checkPipAvail` on xc7a50t: a site-internal pip of variant `v > 0` is usable
//! only while its site holds a BEL of variant `v`, and a pip of variant 0 in any site variant.
//! Each destination wire here is driven only by pips of one variant. Reads the chipdb and the
//! constids that `XC7A50T_CHIPDB` and `XILINX_CONSTIDS` name.

mod common;

use std::path::PathBuf;

use eisenjoch::chipdb::{parse_constids_inc, ChipDb, PipId, WireId};
use eisenjoch::common::{DelayT, PlaceStrength};
use eisenjoch::context::Context;
use eisenjoch::metrics::BoundingBox;
use eisenjoch::netlist::NetId;
use eisenjoch::packer;
use eisenjoch::router::nroute::cost_to_go::CostToGo;
use eisenjoch::router::nroute::{
    astar_route_nroute, floor_penalty, DelayWeight, NRouteCfg, NRouteState,
};
use eisenjoch::router::search::astar::{
    astar_search, default_pip_cost, uphill_search_to, AStarOptions, PathCostModel, VisitBudget,
};
use rstest::rstest;
use rustc_hash::FxHashSet;

const IOB33_OUSED: [&str; 2] = ["X0Y3/IOB_X0Y0.O", "X0Y3/IOB_X0Y0.OUSED_OUT"];
const RAMB18_REGCLK: [&str; 2] = [
    "X19Y5/RAMB18_X0Y0.REGCLKARDRCLK",
    "X19Y5/RAMB18_X0Y0.REGCLKARDRCLKINV_OUT",
];
const RAMB36_RSTRAM: [&str; 2] = [
    "X19Y5/RAMB36_X0Y0.RSTRAMARSTRAML",
    "X19Y5/RAMB36_X0Y0.RSTRAMARSTRAMLINV_OUT",
];
const ILOGIC_IDELMUX: [&str; 2] = ["X1Y3/ILOGIC_X0Y0.DDLY", "X1Y3/ILOGIC_X0Y0.IDELMUX_OUT"];
const IOB33_OINMUX: [&str; 2] = ["X0Y3/IOB_X0Y0.O", "X0Y3/IOB_X0Y0.OINMUX_OUT"];

fn env_path(var: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(var).unwrap_or_else(|| panic!("set {var}")))
}

fn xc7a50t() -> Context {
    let constids =
        std::fs::read_to_string(env_path("XILINX_CONSTIDS")).expect("read XILINX_CONSTIDS");
    let chipdb = ChipDb::load_with_known_constids(
        &env_path("XC7A50T_CHIPDB"),
        &parse_constids_inc(&constids),
    )
    .expect("load XC7A50T_CHIPDB");
    let mut ctx = Context::new(chipdb);
    packer::pack(&mut ctx, None).expect("pack the empty design");
    ctx
}

struct PipDelay;

impl PathCostModel for PipDelay {
    fn pip_cost(&self, ctx: &Context, pip: PipId) -> DelayT {
        default_pip_cost(ctx, pip)
    }

    fn heuristic(&self, _ctx: &Context, _wire: WireId, _dst: WireId) -> DelayT {
        0
    }
}

#[derive(Clone, Copy, Debug)]
enum Kernel {
    Downhill,
    Uphill,
    TwoHeap,
}

fn search(ctx: &Context, kernel: Kernel, src: WireId, dst: WireId) -> Option<Vec<PipId>> {
    match kernel {
        Kernel::Downhill => {
            let sources = FxHashSet::from_iter([src]);
            astar_search(ctx, &PipDelay, &sources, dst, &AStarOptions::default()).path
        }
        Kernel::Uphill => {
            let is_source = |_: &Context, wire: WireId| wire == src;
            uphill_search_to(ctx, &PipDelay, dst, is_source, VisitBudget::Unbounded).path
        }
        Kernel::TwoHeap => {
            let state = NRouteState::new(NRouteCfg::default().negotiation);
            let device = BoundingBox {
                x0: 0,
                y0: 0,
                x1: ctx.chipdb().width() - 1,
                y1: ctx.chipdb().height() - 1,
            };
            let mut cost_to_go = CostToGo::new(ctx, dst, device, floor_penalty(&state.cfg));
            let sources = FxHashSet::from_iter([src]);
            let net = NetId::from_raw(0);
            astar_route_nroute(
                ctx,
                &sources,
                net,
                &state,
                &mut cost_to_go,
                DelayWeight::UNIT,
            )
        }
    }
}

#[rstest]
#[case::iob33_unbound(IOB33_OUSED, None, false)]
#[case::iob33_in_iob33s_variant(IOB33_OUSED, Some(("X0Y3/IOB_X0Y0.IOB33S.OUTBUF", "IOB33S_OUTBUF")), false)]
#[case::iob33_in_iob33_variant(IOB33_OUSED, Some(("X0Y3/IOB_X0Y0.IOB33.OUTBUF", "IOB33_OUTBUF")), true)]
#[case::ramb18_unbound(RAMB18_REGCLK, None, false)]
#[case::ramb18_in_fifo18_variant(RAMB18_REGCLK, Some(("X19Y5/RAMB18_X0Y0.FIFO18E1", "FIFO18E1_FIFO18E1")), false)]
#[case::ramb18_in_ramb18_variant(RAMB18_REGCLK, Some(("X19Y5/RAMB18_X0Y0.RAMB18E1", "RAMB18E1_RAMB18E1")), true)]
#[case::ramb36_in_rambfifo36_variant(RAMB36_RSTRAM, Some(("X19Y5/RAMB36_X0Y0.RAMBFIFO36E1", "RAMBFIFO36E1_RAMBFIFO36E1")), false)]
#[case::ramb36_in_ramb36_variant(RAMB36_RSTRAM, Some(("X19Y5/RAMB36_X0Y0.RAMB36E1", "RAMB36E1_RAMB36E1")), true)]
#[case::ilogic_in_ilogice3_variant(ILOGIC_IDELMUX, Some(("X1Y3/ILOGIC_X0Y0.IDELMUXE3", "ILOGICE3_IDELMUXE3")), false)]
#[case::ilogic_in_ilogice2_variant(ILOGIC_IDELMUX, Some(("X1Y3/ILOGIC_X0Y0.IDELMUX", "ILOGICE2_IDELMUX")), true)]
#[case::variant0_pip_in_iob33_variant(IOB33_OINMUX, Some(("X0Y3/IOB_X0Y0.IOB33.OUTBUF", "IOB33_OUTBUF")), true)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn variant_pip_routes_only_in_its_site_variant(
    #[values(Kernel::Downhill, Kernel::Uphill, Kernel::TwoHeap)] kernel: Kernel,
    #[case] wires: [&str; 2],
    #[case] bound: Option<(&str, &str)>,
    #[case] routable: bool,
) {
    let mut ctx = xc7a50t();
    if let Some((bel, cell_type)) = bound {
        let bel = ctx.chipdb().bel_by_name(bel).expect("BEL exists");
        let cell = common::add_cell(&mut ctx, "variant_cell", cell_type);
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Fixed));
    }
    let wire = |name: &str| ctx.chipdb().wire_by_name(name).expect("wire exists");
    let [src, dst] = wires.map(wire);
    assert_eq!(search(&ctx, kernel, src, dst).is_some(), routable);
}
