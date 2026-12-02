mod common;

use common::{add_cell, add_net, drive, make_example_context};
use eisenjoch::checkpoint::{
    self, CellPlacement, CellSig, Checkpoint, DesignDiff, DesignFingerprint, NetRoute, NetSig,
    CHECKPOINT_VERSION,
};
use eisenjoch::chipdb::PipId;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::netlist::NetId;
use eisenjoch::router::net::bind_net_tree;

#[test]
fn checkpoint_save_load_roundtrip() {
    let cp = Checkpoint {
        version: CHECKPOINT_VERSION,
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
    };

    let tmp_dir = std::env::temp_dir().join("eisenjoch_test_checkpoint");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let path = tmp_dir.join("test_checkpoint.json");

    cp.save_to_file(&path).expect("save should succeed");
    let loaded = Checkpoint::load_from_file(&path).expect("load should succeed");

    assert_eq!(loaded.version, CHECKPOINT_VERSION);
    assert_eq!(loaded.placements.len(), 1);
    assert_eq!(loaded.placements[0].cell_name, "cell_0");
    assert_eq!(loaded.routes.len(), 1);
    assert_eq!(loaded.routes[0].pips.len(), 2);
    assert_eq!(loaded.fingerprint.cell_signatures.len(), 1);
    assert_eq!(loaded.fingerprint.net_signatures.len(), 1);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn checkpoint_version_mismatch() {
    let cp = Checkpoint {
        version: 999,
        placements: vec![],
        routes: vec![],
        fingerprint: DesignFingerprint {
            cell_signatures: vec![],
            net_signatures: vec![],
        },
    };

    let tmp_dir = std::env::temp_dir().join("eisenjoch_test_version");
    let _ = std::fs::create_dir_all(&tmp_dir);
    let path = tmp_dir.join("bad_version.json");

    cp.save_to_file(&path).expect("save should succeed");
    let err = Checkpoint::load_from_file(&path);
    assert!(err.is_err());

    let _ = std::fs::remove_dir_all(&tmp_dir);
}

#[test]
fn diff_no_changes() {
    let fp = DesignFingerprint {
        cell_signatures: vec![CellSig {
            name: "c0".into(),
            cell_type: "LUT6".into(),
            port_count: 2,
        }],
        net_signatures: vec![NetSig {
            name: "n0".into(),
            driver_cell: "c0".into(),
            driver_port: "Q".into(),
            user_count: 1,
        }],
    };

    let diff = DesignDiff::compute(&fp, &fp);
    assert!(!diff.has_changes());
}

#[test]
fn diff_added_cell() {
    let old = DesignFingerprint {
        cell_signatures: vec![],
        net_signatures: vec![],
    };
    let new = DesignFingerprint {
        cell_signatures: vec![CellSig {
            name: "new_cell".into(),
            cell_type: "LUT6".into(),
            port_count: 1,
        }],
        net_signatures: vec![],
    };

    let diff = DesignDiff::compute(&old, &new);
    assert!(diff.has_changes());
    assert_eq!(diff.added_cells.len(), 1);
    assert_eq!(diff.added_cells[0], "new_cell");
    assert!(diff.removed_cells.is_empty());
}

#[test]
fn diff_removed_cell() {
    let old = DesignFingerprint {
        cell_signatures: vec![CellSig {
            name: "old_cell".into(),
            cell_type: "LUT6".into(),
            port_count: 1,
        }],
        net_signatures: vec![],
    };
    let new = DesignFingerprint {
        cell_signatures: vec![],
        net_signatures: vec![],
    };

    let diff = DesignDiff::compute(&old, &new);
    assert!(diff.has_changes());
    assert_eq!(diff.removed_cells.len(), 1);
}

#[test]
fn diff_changed_cell() {
    let old = DesignFingerprint {
        cell_signatures: vec![CellSig {
            name: "c0".into(),
            cell_type: "LUT6".into(),
            port_count: 2,
        }],
        net_signatures: vec![],
    };
    let new = DesignFingerprint {
        cell_signatures: vec![CellSig {
            name: "c0".into(),
            cell_type: "DFF".into(), // type changed
            port_count: 2,
        }],
        net_signatures: vec![],
    };

    let diff = DesignDiff::compute(&old, &new);
    assert!(diff.has_changes());
    assert_eq!(diff.changed_cells.len(), 1);
}

#[test]
fn fingerprint_from_context() {
    let ctx = common::make_context_with_cells(2);
    let fp = checkpoint::compute_fingerprint(&ctx);

    assert_eq!(fp.cell_signatures.len(), 2);
    assert_eq!(fp.net_signatures.len(), 1);
    assert!(fp.cell_signatures[0].name < fp.cell_signatures[1].name);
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
    let cp = checkpoint::build_checkpoint(&saved);

    let mut ctx = make_example_context();
    let (net, pip) = lut_driving_o(&mut ctx, false);
    let report = checkpoint::restore(&mut ctx, &cp).expect("restore");

    assert_eq!((report.nets_restored, report.nets_skipped), (1, 0));
    let dst = ctx.chipdb().pip_dst_wire(pip);
    assert_eq!(ctx.net(net).wires()[&dst].pip, Some(pip));
}

#[test]
fn restore_drops_a_route_whose_wire_another_net_owns() {
    let mut saved = make_example_context();
    lut_driving_o(&mut saved, true);
    let cp = checkpoint::build_checkpoint(&saved);

    let mut ctx = make_example_context();
    let (net, pip) = lut_driving_o(&mut ctx, false);
    let blocker = add_net(&mut ctx, "blocker");
    let dst = ctx.chipdb().pip_dst_wire(pip);
    ctx.bind_wire(dst, blocker, PlaceStrength::Strong);
    let report = checkpoint::restore(&mut ctx, &cp).expect("restore");

    assert_eq!((report.nets_restored, report.nets_skipped), (0, 1));
    assert!(ctx.net(net).wires().is_empty());
    assert_eq!(ctx.wire_binding(dst).map(|(owner, _)| owner), Some(blocker));
}
