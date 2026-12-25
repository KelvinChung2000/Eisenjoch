mod common;

use eisenjoch::chipdb::BelId;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::metrics::{net_hpwl, total_hpwl};
use eisenjoch::netlist::CellId;
use eisenjoch::placer::init::initial_placement;
use eisenjoch::placer::sa::{try_swap, CongestionCache};
use rstest::rstest;

#[rstest]
#[case::floating(false)]
#[case::no_users(true)]
fn hpwl_of_an_unconnected_net_is_zero(#[case] driven: bool) {
    let mut ctx = common::make_context();
    let net = common::add_net(&mut ctx, "n");
    if driven {
        let driver = common::add_cell(&mut ctx, "drv", "LUT6");
        common::drive(&mut ctx, net, driver, "Q");
    }
    assert_eq!(net_hpwl(&ctx, net), 0.0);
}

/// Four LUTs, one on each tile of the 2x2 grid, and one net from `LUT i` to `LUT j` per pair.
fn placed_pairs(pairs: &[(usize, usize)]) -> Context {
    let mut ctx = common::make_context();
    let luts: Vec<CellId> = (0..4)
        .map(|i| {
            let lut = common::add_cell(&mut ctx, &format!("c{i}"), "LUT6");
            assert!(ctx.bind_bel(BelId::new(i, 0), lut, PlaceStrength::Placer));
            lut
        })
        .collect();
    for &(driver, sink) in pairs {
        let net = common::add_net(&mut ctx, &format!("n{driver}"));
        common::drive(&mut ctx, net, luts[driver], "Q");
        common::sink(&mut ctx, net, luts[sink], "A");
    }
    ctx
}

#[rstest]
#[case::adjacent(&[(0, 1)], 1.0)]
#[case::diagonal(&[(0, 3)], 2.0)]
#[case::sums_all_nets(&[(0, 3), (1, 2)], 4.0)]
fn total_hpwl_is_the_box_half_perimeter(#[case] pairs: &[(usize, usize)], #[case] hpwl: f64) {
    assert_eq!(total_hpwl(&placed_pairs(pairs)), hpwl);
}

#[rstest]
#[case(3)]
#[case(4)]
fn initial_placement_gives_each_cell_its_own_bel(#[case] cells: usize) {
    let ctx = initially_placed(cells);
    let used: std::collections::HashSet<BelId> = ctx
        .design
        .iter_alive_cells()
        .map(|(_, cell)| cell.bel.expect("the cell is placed"))
        .collect();
    assert_eq!(used.len(), cells);
}

#[test]
fn initial_placement_too_many_cells_fails() {
    let mut ctx = common::make_context();
    ctx.populate_bel_buckets();
    let cell_type = ctx.id("LUT6");
    for i in 0..5 {
        ctx.design.add_cell(ctx.id(&format!("cell_{i}")), cell_type);
    }
    assert!(initial_placement(&mut ctx).is_err());
}

#[test]
fn initial_placement_skips_already_placed() {
    let mut ctx = common::make_context_with_cells(2);
    let cell_idx = ctx.design.cell_by_name(ctx.id("cell_0")).unwrap();
    let bel = BelId::new(0, 0);
    ctx.bind_bel(bel, cell_idx, PlaceStrength::Placer);
    initial_placement(&mut ctx).unwrap();
    assert_eq!(ctx.design.cell(cell_idx).bel, Some(bel));
}

fn initially_placed(cells: usize) -> Context {
    let mut ctx = common::make_context_with_cells(cells);
    initial_placement(&mut ctx).expect("initial placement");
    ctx
}

fn placed_cell(ctx: &Context, name: &str) -> (CellId, BelId) {
    let cell = ctx
        .design
        .cell_by_name(ctx.id(name))
        .expect("the cell exists");
    (cell, ctx.design.cell(cell).bel.expect("the cell is placed"))
}

#[test]
fn swap_to_empty_bel() {
    let mut ctx = initially_placed(1);
    let (cell, old_bel) = placed_cell(&ctx, "cell_0");
    let empty_bel = ctx.bels().map(|b| b.id()).find(|&b| b != old_bel).unwrap();
    assert!(try_swap(&mut ctx, cell, empty_bel, None).is_some());
    assert_eq!(ctx.design.cell(cell).bel, Some(empty_bel));
}

#[test]
fn swap_same_bel_is_noop() {
    let mut ctx = initially_placed(1);
    let (cell, bel) = placed_cell(&ctx, "cell_0");
    assert!(try_swap(&mut ctx, cell, bel, None).is_none());
}

#[rstest]
fn a_swap_exchanges_two_cells_until_it_is_reverted(#[values(false, true)] congestion: bool) {
    let mut ctx = initially_placed(2);
    let mut cache = congestion.then(|| CongestionCache::new(&ctx));
    let cost = |cache: &Option<CongestionCache>| {
        cache
            .as_ref()
            .map_or(0.0, CongestionCache::total_congestion_cost)
    };
    let cost_before = cost(&cache);
    assert!(cost_before >= 0.0);
    let (cell0, bel0) = placed_cell(&ctx, "cell_0");
    let (cell1, bel1) = placed_cell(&ctx, "cell_1");
    let bels = |ctx: &Context| [cell0, cell1].map(|cell| ctx.design.cell(cell).bel);

    let swap = try_swap(&mut ctx, cell0, bel1, cache.as_mut()).expect("the swap is legal");
    assert!(swap.delta_congestion.is_finite());
    assert_eq!(bels(&ctx), [Some(bel1), Some(bel0)]);

    swap.revert(&mut ctx, cache.as_mut());
    assert_eq!(bels(&ctx), [Some(bel0), Some(bel1)]);
    assert!((cost_before - cost(&cache)).abs() < 1e-9);
}
