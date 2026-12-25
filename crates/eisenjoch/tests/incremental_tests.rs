mod common;

use eisenjoch::context::Context;
use eisenjoch::netlist::CellId;
use eisenjoch::placer::heap::PlacerHeapCfg;
use eisenjoch::placer::sa::PlacerSaCfg;
use eisenjoch::placer::{Placer, PlacerHeap, PlacerSa};
use eisenjoch::router::nroute::{NRoute, NRouteCfg};
use eisenjoch::router::Router;
use rstest::rstest;

fn cell(ctx: &Context, name: &str) -> CellId {
    let name = ctx.id(name);
    ctx.design.cell_by_name(name).expect("a cell of the design")
}

#[rstest]
#[case::heap(PlacerHeap, PlacerHeapCfg::default())]
#[case::sa(PlacerSa, PlacerSaCfg::default())]
fn place_cells_places_only_its_targets<P: Placer>(#[case] placer: P, #[case] cfg: P::Config) {
    let mut ctx = common::make_context_with_cells(3);
    placer.place(&mut ctx, &cfg).expect("full placement");
    let (kept, target) = (cell(&ctx, "cell_0"), cell(&ctx, "cell_1"));
    let kept_bel = ctx.cell(kept).bel_id();
    let target_bel = ctx.cell(target).bel_id().expect("a placed cell");
    ctx.unbind_bel(target_bel);

    placer
        .place_cells(&mut ctx, &cfg, &[target])
        .expect("incremental placement");

    assert!(kept_bel.is_some());
    assert_eq!(ctx.cell(kept).bel_id(), kept_bel);
    assert!(ctx.cell(target).bel_id().is_some());
}

#[test]
fn nroute_accepts_a_design_without_nets() {
    let mut ctx = common::make_context();
    let cfg = NRouteCfg::default();
    NRoute.route(&mut ctx, &cfg).expect("empty design");
    NRoute.route_nets(&mut ctx, &cfg, &[]).expect("empty list");
}
