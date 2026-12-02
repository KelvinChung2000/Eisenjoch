//! The `xc7_large` chipdb must encode long wires (LH/LV) as connected nodes. Loads the
//! `.bin` built from `chip_database/` and skips when it has not been built.

use eisenjoch::chipdb::{ChipDb, PipId, WireId};
use rustc_hash::FxHashSet;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

fn chipdb_path() -> Option<PathBuf> {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let candidates = [
        Path::new(manifest_dir).join("../../chip_database/xc7_large.bin"),
        Path::new("chip_database/xc7_large.bin").to_path_buf(),
    ];
    candidates.into_iter().find(|p| p.exists())
}

fn load_db() -> Option<ChipDb> {
    let path = chipdb_path()?;
    ChipDb::load(&path).ok()
}

fn find_mid_clb_tile(db: &ChipDb) -> i32 {
    let mid_x = db.width() / 2;
    let mid_y = db.height() / 2;
    let clb_tt = (0..db.num_tile_types() as i32)
        .find(|&idx| {
            (0..db.num_tiles())
                .any(|t| db.tile_type_index(t) == idx && db.tile_type_name(t) == "CLB")
        })
        .expect("chipdb has no CLB tile type");
    (0..db.num_tiles())
        .filter(|&t| db.tile_type_index(t) == clb_tt)
        .min_by_key(|&t| {
            let (x, y) = db.tile_xy(t);
            (x - mid_x).abs() + (y - mid_y).abs()
        })
        .expect("no CLB tile instance")
}

fn wire_peer_count(db: &ChipDb, wire: WireId) -> usize {
    let mut n = 0;
    db.node_wires_cb(wire, |_| n += 1);
    n
}

fn find_wires_by_name_prefix(db: &ChipDb, tile: i32, prefix: &str) -> Vec<(String, WireId)> {
    let tt = db.tile_type_by_index(db.tile_type_index(tile));
    let n_wires = tt.wires.len();
    let mut out = Vec::new();
    for wi in 0..n_wires {
        let wire = WireId::new(tile, wi as i32);
        let name = db.wire_name(wire).to_string();
        if name.starts_with(prefix) {
            out.push((name, wire));
        }
    }
    out
}

/// LH (12-tile long horizontal) taps, `M1_LH*` in the composite, must belong to nodes
/// spanning at least two composite columns.
#[test]
fn m1_lh_wires_have_node_peers() {
    let Some(db) = load_db() else {
        eprintln!("skipping: chip_database/xc7_large.bin not present");
        return;
    };
    let tile = find_mid_clb_tile(&db);
    let lh_wires = find_wires_by_name_prefix(&db, tile, "M1_LH");
    assert!(
        !lh_wires.is_empty(),
        "no M1_LH* wires found in mid-chip CLB tile"
    );

    let mut zero_peer = Vec::new();
    for (name, wire) in &lh_wires {
        let peers = wire_peer_count(&db, *wire);
        if peers == 0 {
            zero_peer.push(name.clone());
        }
    }
    assert!(
        zero_peer.is_empty(),
        "{} of {} M1_LH wires have zero node peers (chipdb LH connectivity broken): {:?}",
        zero_peer.len(),
        lh_wires.len(),
        zero_peer
    );
}

/// The M0..M3 LH wires at one tap index of a composite must unify into a node reaching
/// at least 3 composite columns.
#[test]
fn lh_nodes_span_multiple_columns() {
    let Some(db) = load_db() else {
        eprintln!("skipping: chip_database/xc7_large.bin not present");
        return;
    };
    let tile = find_mid_clb_tile(&db);
    let (tx, _ty) = db.tile_xy(tile);

    let mut candidates: Vec<(String, WireId)> = Vec::new();
    for prefix in ["M0_CLBLL_LH", "M1_LH", "M2_LH", "M3_CLBLM_LH"] {
        candidates.extend(find_wires_by_name_prefix(&db, tile, prefix));
    }
    assert!(!candidates.is_empty(), "no LH wires found");

    let mut max_dx_span = 0i32;
    for (_name, wire) in &candidates {
        let mut xs: FxHashSet<i32> = FxHashSet::default();
        db.node_wires_cb(*wire, |nw| {
            let (nx, _) = db.tile_xy(nw.tile());
            xs.insert(nx - tx);
        });
        if let (Some(&lo), Some(&hi)) = (xs.iter().min(), xs.iter().max()) {
            let span = hi - lo;
            if span > max_dx_span {
                max_dx_span = span;
            }
        }
    }
    // LH spans 12 INT tiles = 6 composite columns; one column or less means the
    // long-wire topology is lost.
    assert!(
        max_dx_span >= 3,
        "best LH node only spans {} composite columns; expected >= 3",
        max_dx_span
    );
}

/// Pure-chipdb BFS from a left-column IOB `IO{N}_O` to any right-column IOB `IO{N}_I`
/// through PIPs and node equivalence, catching LH gaps across DSP/BRAM composites.
#[test]
fn left_io_reaches_right_io() {
    let Some(db) = load_db() else {
        eprintln!("skipping: chip_database/xc7_large.bin not present");
        return;
    };

    let h = db.height();

    let (mut min_iob_x, mut max_iob_x) = (i32::MAX, i32::MIN);
    for t in 0..db.num_tiles() {
        let tt_name = db.tile_type_name(t);
        if tt_name != "IOB_W" && tt_name != "IOB_E" {
            continue;
        }
        let (tx, _) = db.tile_xy(t);
        if tx < min_iob_x {
            min_iob_x = tx;
        }
        if tx > max_iob_x {
            max_iob_x = tx;
        }
    }
    assert!(
        max_iob_x > min_iob_x,
        "expected two IOB columns, got min={} max={}",
        min_iob_x,
        max_iob_x
    );

    let mid_y = h / 2;
    let collect_wires = |col: i32, prefix: &str| -> Vec<WireId> {
        let mut out = Vec::new();
        for t in 0..db.num_tiles() {
            let tt_name = db.tile_type_name(t);
            if tt_name != "IOB_W" && tt_name != "IOB_E" {
                continue;
            }
            let (tx, ty) = db.tile_xy(t);
            if tx != col || (ty - mid_y).abs() >= 8 {
                continue;
            }
            let tt = db.tile_type_by_index(db.tile_type_index(t));
            for wi in 0..tt.wires.len() {
                let wire = WireId::new(t, wi as i32);
                let name = db.wire_name(wire).to_string();
                if name.starts_with(prefix) {
                    out.push(wire);
                }
            }
        }
        out
    };
    let left_sources = collect_wires(min_iob_x, "IO0_O");
    let right_sinks: FxHashSet<WireId> = collect_wires(max_iob_x, "IO0_I").into_iter().collect();
    assert!(!left_sources.is_empty(), "no left IO0_O source wires found");
    assert!(!right_sinks.is_empty(), "no right IO0_I sinks found");

    // The chipdb has ~60M wires, so BFS_CAP bounds the search.
    let cap = eisenjoch::env::var::<usize>("BFS_CAP").unwrap_or(150_000_000);

    let src = left_sources[0];
    let (sx, _sy) = db.tile_xy(src.tile());
    let mut visited: FxHashSet<WireId> = FxHashSet::default();
    let mut queue: VecDeque<WireId> = VecDeque::new();
    visited.insert(src);
    queue.push_back(src);

    let mut popped = 0usize;
    let mut max_dx = 0i32;
    let mut reached: Option<WireId> = None;
    while let Some(wire) = queue.pop_front() {
        popped += 1;
        if popped > cap {
            break;
        }
        if right_sinks.contains(&wire) {
            reached = Some(wire);
            break;
        }
        let (wx, _) = db.tile_xy(wire.tile());
        let dx = wx - sx;
        if dx.abs() > max_dx {
            max_dx = dx.abs();
        }

        let info = db.wire_info(wire);
        for &pip_idx in info.pips_downhill.get() {
            let pip = PipId::new(wire.tile(), pip_idx);
            let dst = db.pip_dst_wire(pip);
            if visited.insert(dst) {
                queue.push_back(dst);
            }
        }
        db.node_wires_cb(wire, |nw| {
            if visited.insert(nw) {
                queue.push_back(nw);
            }
        });
    }

    assert!(
        reached.is_some(),
        "left IOB (x={}) cannot reach any right IOB (x={}); \
         BFS popped={} visited={} max_dx_seen={} \
         — LH chain is broken across DSP/BRAM composites",
        min_iob_x,
        max_iob_x,
        popped,
        visited.len(),
        max_dx
    );
}

/// LV (18-tile long vertical) must form nodes; failure means more than LH regressed.
#[test]
fn lv_nodes_span_multiple_rows() {
    let Some(db) = load_db() else {
        eprintln!("skipping: chip_database/xc7_large.bin not present");
        return;
    };
    let tile = find_mid_clb_tile(&db);
    let (_tx, ty) = db.tile_xy(tile);

    let mut candidates: Vec<(String, WireId)> = Vec::new();
    for prefix in ["M1_LV", "M2_LV"] {
        candidates.extend(find_wires_by_name_prefix(&db, tile, prefix));
    }
    assert!(!candidates.is_empty(), "no LV wires found");

    let mut max_dy_span = 0i32;
    for (_name, wire) in &candidates {
        let mut ys: FxHashSet<i32> = FxHashSet::default();
        db.node_wires_cb(*wire, |nw| {
            let (_, ny) = db.tile_xy(nw.tile());
            ys.insert(ny - ty);
        });
        if let (Some(&lo), Some(&hi)) = (ys.iter().min(), ys.iter().max()) {
            let span = hi - lo;
            if span > max_dy_span {
                max_dy_span = span;
            }
        }
    }
    assert!(
        max_dy_span >= 10,
        "best LV node only spans {} rows; expected >= 10",
        max_dy_span
    );
}
