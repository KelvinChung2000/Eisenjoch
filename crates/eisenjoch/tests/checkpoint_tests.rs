mod common;

use common::{add_cell, add_net, drive, make_context_with_cells, make_example_context};
use eisenjoch::checkpoint::{
    build_checkpoint, restore, save, CellPlacement, CellSig, Checkpoint, CheckpointError,
    DesignFingerprint, NetRoute, NetSig, CHECKPOINT_VERSION,
};
use eisenjoch::chipdb::PipId;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::netlist::NetId;
use eisenjoch::placer::heap::PlacerHeapCfg;
use eisenjoch::placer::{Placer, PlacerHeap};
use eisenjoch::router::net::bind_net_tree;
use rstest::rstest;

fn save_and_load(checkpoint: &Checkpoint) -> Result<Checkpoint, CheckpointError> {
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("checkpoint.json");
    checkpoint.save_to_file(&path).expect("save");
    Checkpoint::load_from_file(&path)
}

fn checkpoint_with_version(version: u32) -> Checkpoint {
    Checkpoint {
        version,
        placements: vec![CellPlacement {
            cell_name: "cell_0".into(),
            cell_type: "LUT6".into(),
            bel_tile: 0,
            bel_index: 0,
            bel_name: "LUT6_0".into(),
            tile_name: "CLB_X0Y0".into(),
            tile_type: "CLB".into(),
            strength: 3,
        }],
        routes: vec![NetRoute {
            net_name: "net_0".into(),
            source_wire_tile: 0,
            source_wire_index: 0,
            source_wire_name: "CLB_X0Y0/O0".into(),
            pips: vec![(0, 1), (1, 2)],
            pip_names: vec!["CLB_X0Y0/I0.O0".into(), "CLB_X0Y1/I1.O1".into()],
        }],
        fingerprint: DesignFingerprint {
            cell_signatures: vec![CellSig {
                name: "cell_0".into(),
                cell_type: "LUT6".into(),
                port_count: 2,
            }],
            net_signatures: vec![NetSig {
                name: "net_0".into(),
                driver_cell: "cell_0".into(),
                driver_port: "Q".into(),
                user_count: 1,
            }],
        },
    }
}

#[test]
fn a_checkpoint_file_loads_as_it_was_saved() {
    let checkpoint = checkpoint_with_version(CHECKPOINT_VERSION);
    let loaded = save_and_load(&checkpoint).expect("load");
    assert_eq!(
        serde_json::to_value(&loaded).expect("loaded JSON"),
        serde_json::to_value(&checkpoint).expect("saved JSON")
    );
}

#[test]
fn load_refuses_another_version() {
    assert!(matches!(
        save_and_load(&checkpoint_with_version(999)),
        Err(CheckpointError::VersionMismatch {
            expected: CHECKPOINT_VERSION,
            found: 999
        })
    ));
}

#[test]
fn the_fingerprint_lists_cells_and_nets_by_name() {
    let fingerprint = build_checkpoint(&make_context_with_cells(2)).fingerprint;
    let cells = &fingerprint.cell_signatures;
    assert_eq!(cells.len(), 2);
    assert_eq!(fingerprint.net_signatures.len(), 1);
    assert!(cells[0].name < cells[1].name);
}

/// A checkpoint of `cells` LUTs that HeAP placed on the synthetic chipdb.
fn placed_checkpoint(cells: usize) -> Checkpoint {
    let mut ctx = make_context_with_cells(cells);
    PlacerHeap
        .place(&mut ctx, &PlacerHeapCfg::default())
        .expect("place");
    let dir = tempfile::tempdir().expect("temporary directory");
    let path = dir.path().join("checkpoint.json");
    save(&ctx, &path).expect("save");
    Checkpoint::load_from_file(&path).expect("load")
}

#[rstest]
#[case::unchanged(2, 2, None, (2, 0, 0))]
#[case::cell_removed(3, 2, None, (2, 1, 0))]
#[case::cell_added(2, 3, None, (2, 0, 1))]
#[case::cell_retyped(2, 2, Some("DFF"), (1, 1, 1))]
fn restore_binds_the_cells_that_did_not_change(
    #[case] saved_cells: usize,
    #[case] current_cells: usize,
    #[case] new_type: Option<&str>,
    #[case] (restored, skipped, to_place): (usize, usize, usize),
) {
    let checkpoint = placed_checkpoint(saved_cells);
    let mut ctx = make_context_with_cells(current_cells);
    if let Some(new_type) = new_type {
        let new_type = ctx.id(new_type);
        let cell = ctx.design.cell_by_name(ctx.id("cell_1")).expect("cell_1");
        ctx.design.cell_edit(cell).set_type(new_type);
    }

    let report = restore(&mut ctx, &checkpoint);

    assert_eq!(
        (report.cells_restored, report.cells_skipped),
        (restored, skipped)
    );
    assert_eq!(report.cells_to_place.len(), to_place);
    let placed = ctx.design.iter_alive_cells().filter(|(_, c)| c.is_placed());
    assert_eq!(placed.count(), restored);
}

#[test]
fn placement_after_restore_keeps_the_restored_bels() {
    let checkpoint = placed_checkpoint(2);
    let mut ctx = make_context_with_cells(2);
    restore(&mut ctx, &checkpoint);
    let bels =
        |ctx: &Context| -> Vec<_> { ctx.design.iter_alive_cells().map(|(_, c)| c.bel).collect() };
    let restored = bels(&ctx);

    PlacerHeap
        .place(&mut ctx, &PlacerHeapCfg::default())
        .expect("place after restore");

    assert!(restored.iter().all(Option::is_some));
    assert_eq!(bels(&ctx), restored);
}

const LOGIC_TILE: (i32, i32) = (3, 3);

/// A LUT on the example chipdb's logic tile driving net "o" through one pip,
/// routed when `routed` is set.
fn lut_driving_o(ctx: &mut Context, routed: bool) -> (NetId, PipId) {
    let chipdb = ctx.chipdb();
    let tile = chipdb.tile_by_xy(LOGIC_TILE.0, LOGIC_TILE.1);
    let bel = chipdb
        .bels()
        .find(|&bel| bel.tile() == tile && chipdb.bel_name(bel) == "L0_LUT")
        .expect("logic tile has L0_LUT");
    let pip = chipdb
        .pips()
        .find(|&pip| {
            pip.tile() == tile
                && chipdb.wire_name(chipdb.pip_src_tile_wire(pip)) == "L0_O"
                && chipdb.wire_name(chipdb.pip_dst_tile_wire(pip)) == "L0_D"
        })
        .expect("logic tile has pip L0_O -> L0_D");
    let lut = add_cell(ctx, "lut", "LUT6");
    let net = add_net(ctx, "o");
    drive(ctx, net, lut, "O");
    if routed {
        assert!(ctx.bind_bel(bel, lut, PlaceStrength::Placer));
        let source = ctx.chipdb().pip_src_wire(pip);
        bind_net_tree(ctx, net, source, [pip]).expect("wires are free");
    }
    (net, pip)
}

#[test]
fn restore_rebinds_saved_route() {
    let mut saved = make_example_context();
    lut_driving_o(&mut saved, true);
    let cp = build_checkpoint(&saved);

    let mut ctx = make_example_context();
    let (net, pip) = lut_driving_o(&mut ctx, false);
    let report = restore(&mut ctx, &cp);

    assert_eq!((report.nets_restored, report.nets_skipped), (1, 0));
    let dst = ctx.chipdb().pip_dst_wire(pip);
    assert_eq!(ctx.net(net).wires()[&dst].pip, Some(pip));
}

#[test]
fn restore_drops_a_route_whose_wire_another_net_owns() {
    let mut saved = make_example_context();
    lut_driving_o(&mut saved, true);
    let cp = build_checkpoint(&saved);

    let mut ctx = make_example_context();
    let (net, pip) = lut_driving_o(&mut ctx, false);
    let blocker = add_net(&mut ctx, "blocker");
    let dst = ctx.chipdb().pip_dst_wire(pip);
    ctx.bind_wire(dst, blocker, PlaceStrength::Strong);
    let report = restore(&mut ctx, &cp);

    assert_eq!((report.nets_restored, report.nets_skipped), (0, 1));
    assert!(ctx.net(net).wires().is_empty());
    assert_eq!(ctx.wire_binding(dst).map(|(owner, _)| owner), Some(blocker));
}
