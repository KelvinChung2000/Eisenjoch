mod common;

use eisenjoch::checkpoint;
use eisenjoch::placer::heap::PlacerHeapCfg;
use eisenjoch::placer::sa::PlacerSaCfg;
use eisenjoch::placer::{Placer, PlacerHeap, PlacerSa};
use eisenjoch::router::router1::{Router1, Router1Cfg};
use eisenjoch::router::Router;

#[test]
fn heap_place_cells_places_only_target() {
    let mut ctx = common::make_context_with_cells(3);
    let cfg = PlacerHeapCfg::default();

    PlacerHeap
        .place(&mut ctx, &cfg)
        .expect("full placement should succeed");

    let cell0_name = ctx.id("cell_0");
    let cell0_idx = ctx.design.cell_by_name(cell0_name).unwrap();
    let cell0_bel = ctx.cell(cell0_idx).bel_id().unwrap();

    let cell1_name = ctx.id("cell_1");
    let cell1_idx = ctx.design.cell_by_name(cell1_name).unwrap();
    let cell1_bel = ctx.cell(cell1_idx).bel_id().unwrap();
    ctx.unbind_bel(cell1_bel);

    PlacerHeap
        .place_cells(&mut ctx, &cfg, &[cell1_idx])
        .expect("incremental placement should succeed");

    assert_eq!(ctx.cell(cell0_idx).bel_id(), Some(cell0_bel));
    assert!(ctx.cell(cell1_idx).bel_id().is_some());
}

#[test]
fn sa_place_cells_places_only_target() {
    let mut ctx = common::make_context_with_cells(3);
    let cfg = PlacerSaCfg::default();

    PlacerSa
        .place(&mut ctx, &cfg)
        .expect("full placement should succeed");

    let cell0_name = ctx.id("cell_0");
    let cell0_idx = ctx.design.cell_by_name(cell0_name).unwrap();
    let cell0_bel = ctx.cell(cell0_idx).bel_id().unwrap();

    let cell1_name = ctx.id("cell_1");
    let cell1_idx = ctx.design.cell_by_name(cell1_name).unwrap();
    let cell1_bel = ctx.cell(cell1_idx).bel_id().unwrap();
    ctx.unbind_bel(cell1_bel);

    PlacerSa
        .place_cells(&mut ctx, &cfg, &[cell1_idx])
        .expect("incremental placement should succeed");

    assert_eq!(ctx.cell(cell0_idx).bel_id(), Some(cell0_bel));
    assert!(ctx.cell(cell1_idx).bel_id().is_some());
}

#[test]
fn router1_route_net_on_empty_design() {
    // The synthetic chipdb has no BEL pin wires, so only an empty design can route.
    let mut ctx = common::make_context();
    let cfg = Router1Cfg::default();
    Router1
        .route(&mut ctx, &cfg)
        .expect("routing empty design should succeed");
}

#[test]
fn router1_route_nets_empty() {
    let mut ctx = common::make_context();
    let cfg = Router1Cfg::default();
    Router1
        .route_nets(&mut ctx, &cfg, &[])
        .expect("route_nets with empty list should succeed");
}

#[test]
fn save_restore_roundtrip() {
    let mut ctx = common::make_context_with_cells(2);
    let cfg = PlacerHeapCfg::default();
    PlacerHeap.place(&mut ctx, &cfg).expect("place");

    let tmp_dir = std::env::temp_dir().join("eisenjoch_test_incr");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let cp_path = tmp_dir.join("test.json");
    checkpoint::save(&ctx, &cp_path).expect("save");

    let mut ctx2 = common::make_context_with_cells(2);

    let cp = checkpoint::Checkpoint::load_from_file(&cp_path).expect("load");
    let report = checkpoint::restore(&mut ctx2, &cp).expect("restore");

    assert_eq!(report.cells_restored, 2);
    assert_eq!(report.cells_skipped, 0);
    assert!(report.cells_to_place.is_empty());

    for (_ci, cell) in ctx2.design.iter_alive_cells() {
        assert!(cell.bel.is_some(), "restored cells should be placed");
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn place_after_restore_skips_fixed_cells() {
    let mut ctx = common::make_context_with_cells(2);
    let cfg = PlacerHeapCfg::default();
    PlacerHeap.place(&mut ctx, &cfg).expect("place");

    let tmp_dir = std::env::temp_dir().join("eisenjoch_test_place_after_restore");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let cp_path = tmp_dir.join("test.json");
    checkpoint::save(&ctx, &cp_path).expect("save");

    let mut ctx2 = common::make_context_with_cells(2);
    let cp = checkpoint::Checkpoint::load_from_file(&cp_path).expect("load");
    checkpoint::restore(&mut ctx2, &cp).expect("restore");

    PlacerHeap
        .place(&mut ctx2, &cfg)
        .expect("placement after restore should succeed");

    for (_ci, cell) in ctx2.design.iter_alive_cells() {
        assert!(cell.bel.is_some());
    }

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn partial_restore_extra_checkpoint_cells() {
    let mut ctx = common::make_context_with_cells(3);
    let cfg = PlacerHeapCfg::default();
    PlacerHeap.place(&mut ctx, &cfg).expect("place");

    let tmp_dir = std::env::temp_dir().join("eisenjoch_test_incr_partial");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let cp_path = tmp_dir.join("test.json");
    checkpoint::save(&ctx, &cp_path).expect("save");

    let mut ctx2 = common::make_context_with_cells(2);

    let cp = checkpoint::Checkpoint::load_from_file(&cp_path).expect("load");
    let report = checkpoint::restore(&mut ctx2, &cp).expect("restore");

    // cell_2 is in the checkpoint but not in the new design.
    assert_eq!(report.cells_restored, 2);
    assert!(report.cells_to_place.is_empty());

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
