//! The `xc7_large` chipdb must encode long wires (LH/LV) as connected nodes. Reads the
//! `.bin` that `chip_database/` builds.

use eisenjoch::chipdb::testutil::{Neighbours, RawRecords};
use eisenjoch::chipdb::{ChipDb, DeviceSet, WireId};
use rstest::rstest;
use rustc_hash::FxHashSet;
use std::collections::VecDeque;
use std::path::Path;

/// The breadth-first search may pop this many of the ~60M wires. `BFS_CAP` replaces it.
const BFS_CAP: usize = 150_000_000;

fn load_db() -> ChipDb {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../chip_database/xc7_large.bin");
    ChipDb::load(&path).expect("chip_database/ builds xc7_large.bin")
}

fn mid_clb_tile(db: &ChipDb) -> i32 {
    let (mid_x, mid_y) = (db.width() / 2, db.height() / 2);
    (0..db.num_tiles())
        .filter(|&tile| db.tile_type_name(tile) == "CLB")
        .min_by_key(|&tile| {
            let (x, y) = db.tile_xy(tile);
            (x - mid_x).abs() + (y - mid_y).abs()
        })
        .expect("the chipdb has a CLB tile")
}

fn wires_by_prefix(db: &ChipDb, tile: i32, prefix: &str) -> Vec<WireId> {
    let wires = 0..db.tile_type(tile).wires.len();
    wires
        .map(|index| WireId::new(tile, index as i32))
        .filter(|&wire| db.wire_name(wire).starts_with(prefix))
        .collect()
}

fn node_peers(db: &ChipDb, wire: WireId) -> Vec<WireId> {
    let mut peers = Vec::new();
    db.node_wires_cb(wire, |peer| peers.push(peer));
    peers
}

/// LH (12-tile long horizontal) taps, `M1_LH*` in the composite, must belong to nodes
/// spanning at least two composite columns.
#[test]
#[ignore = "needs chip_database/xc7_large.bin"]
fn m1_lh_wires_have_node_peers() {
    let db = load_db();
    let wires = wires_by_prefix(&db, mid_clb_tile(&db), "M1_LH");
    assert!(!wires.is_empty(), "the mid-chip CLB tile has M1_LH wires");

    let alone: Vec<&str> = wires
        .iter()
        .filter(|&&wire| node_peers(&db, wire).is_empty())
        .map(|&wire| db.wire_name(wire))
        .collect();
    assert!(
        alone.is_empty(),
        "{} of {} M1_LH wires have no node peers: {alone:?}",
        alone.len(),
        wires.len(),
    );
}

/// The taps of a composite must unify into nodes. LH spans 12 INT tiles, which are 6 composite
/// columns, and LV spans 18 rows; a node of one column or row means the long wire is lost.
#[rstest]
#[case::lh_columns(&["M0_CLBLL_LH", "M1_LH", "M2_LH", "M3_CLBLM_LH"], |(x, _)| x, 3)]
#[case::lv_rows(&["M1_LV", "M2_LV"], |(_, y)| y, 10)]
#[ignore = "needs chip_database/xc7_large.bin"]
fn long_wire_nodes_span(
    #[case] prefixes: &[&str],
    #[case] coordinate: fn((i32, i32)) -> i32,
    #[case] least_span: i32,
) {
    let db = load_db();
    let tile = mid_clb_tile(&db);
    let span = |wire| {
        let peers = node_peers(&db, wire);
        let along = || peers.iter().map(|peer| coordinate(db.tile_xy(peer.tile())));
        along().max().unwrap_or(0) - along().min().unwrap_or(0)
    };
    let best = prefixes
        .iter()
        .flat_map(|prefix| wires_by_prefix(&db, tile, prefix))
        .map(span)
        .max()
        .expect("the tile has long wires");
    assert!(best >= least_span, "the best node spans only {best}");
}

/// Breadth-first search from a left-column IOB `IO{N}_O` to any right-column IOB `IO{N}_I`
/// through PIPs and node equivalence, catching LH gaps across DSP/BRAM composites.
#[test]
#[ignore = "needs chip_database/xc7_large.bin"]
fn left_io_reaches_right_io() {
    let db = load_db();
    let iob_tiles: Vec<i32> = (0..db.num_tiles())
        .filter(|&tile| matches!(db.tile_type_name(tile), "IOB_W" | "IOB_E"))
        .collect();
    let column = |tile: i32| db.tile_xy(tile).0;
    let columns = || iob_tiles.iter().map(|&tile| column(tile));
    let left = columns().min().expect("the chipdb has IOB tiles");
    let right = columns().max().expect("the chipdb has IOB tiles");
    assert!(right > left, "two IOB columns, got {left} and {right}");

    let mid_y = db.height() / 2;
    let io_wires = |x: i32, prefix: &str| -> Vec<WireId> {
        iob_tiles
            .iter()
            .filter(|&&tile| column(tile) == x && (db.tile_xy(tile).1 - mid_y).abs() < 8)
            .flat_map(|&tile| wires_by_prefix(&db, tile, prefix))
            .collect()
    };
    let source = io_wires(left, "IO0_O")[0];
    let sinks: DeviceSet<WireId> = io_wires(right, "IO0_I").into_iter().collect();
    assert!(!sinks.is_empty(), "the right column has IO0_I sinks");

    let cap = eisenjoch::env::var("BFS_CAP").unwrap_or(BFS_CAP);
    let graph = db.routing_graph();
    let mut visited = FxHashSet::from_iter([source]);
    let mut queue = VecDeque::from([source]);
    let mut popped = 0usize;
    let mut farthest = 0i32;
    let reached = loop {
        let Some(wire) = queue.pop_front().filter(|_| popped < cap) else {
            break false;
        };
        popped += 1;
        if sinks.contains(&wire) {
            break true;
        }
        farthest = farthest.max((column(wire.tile()) - left).abs());
        let downhill = graph.downhill_of(wire).map(|arc| graph.wire(arc.node));
        for next in downhill.chain(node_peers(&db, wire)) {
            if visited.insert(next) {
                queue.push_back(next);
            }
        }
    };
    assert!(
        reached,
        "left IOB (x={left}) cannot reach any right IOB (x={right}): popped={popped} \
         visited={} farthest={farthest}, so the LH chain breaks across DSP/BRAM composites",
        visited.len(),
    );
}
