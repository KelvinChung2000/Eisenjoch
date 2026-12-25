//! Integration tests on the 10x10 example arch chipdb committed as
//! `tests/fixtures/example.bin` (rebuilt by `tests/fixtures/build_chipdb.sh`).

mod common;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use eisenjoch::chipdb::{BelId, BelPinPod, ChipDb, PipArc, TileTypePod};
use eisenjoch::common::{ClockEdge, PlaceStrength};
use eisenjoch::context::{BelPin, Context};
use eisenjoch::netlist::CellId;
use eisenjoch::placer::heap::{place_heap, PlacerHeapCfg};
use eisenjoch::placer::legalize::{legalize, sorted_legalize};
use eisenjoch::placer::type_aware::TypeAwarePlacement;
use eisenjoch::placer::{refine_placement, RefineCfg};
use eisenjoch::read_packed;
use eisenjoch::router::nroute::NRouteCfg;
use eisenjoch::router::{NRoute, Router};
use rstest::rstest;

use PipSide::{Downhill, Uphill};

fn find_bel(ctx: &Context, bel_type: &str) -> BelId {
    ctx.chipdb()
        .bels()
        .find(|&bel| ctx.chipdb().bel_type(bel) == bel_type)
        .unwrap_or_else(|| panic!("should find a {bel_type} BEL"))
}

fn find_tile(chipdb: &ChipDb, tile_type: &str) -> i32 {
    (0..chipdb.num_tiles())
        .find(|&t| chipdb.tile_type_name(t) == tile_type)
        .unwrap_or_else(|| panic!("should find a {tile_type} tile"))
}

fn tile_wire_name<'a>(chipdb: &'a ChipDb, wire: &eisenjoch::chipdb::TileWireDataPod) -> &'a str {
    let name_id: i32 = unsafe { read_packed!(*wire, name) };
    chipdb.constid_str(name_id).unwrap_or("<unknown>")
}

fn find_wire_in_tile(chipdb: &ChipDb, tt: &TileTypePod, name: &str) -> usize {
    tt.wires
        .get()
        .iter()
        .enumerate()
        .find_map(|(i, w)| (tile_wire_name(chipdb, w) == name).then_some(i))
        .unwrap_or_else(|| panic!("tile should have wire {name}"))
}

#[derive(Clone, Copy, Debug)]
enum PipSide {
    Uphill,
    Downhill,
}

/// Names of the wires on the other end of the pips on one side of a tile wire.
fn far_wire_names(
    chipdb: &ChipDb,
    tt: &TileTypePod,
    wire_idx: usize,
    side: PipSide,
) -> Vec<String> {
    let wire = &tt.wires.get()[wire_idx];
    let pips = match side {
        Uphill => &wire.pips_uphill,
        Downhill => &wire.pips_downhill,
    };
    pips.get()
        .iter()
        .map(|&pip_idx| {
            let pip = &tt.pips.get()[pip_idx as usize];
            let far: i32 = match side {
                Uphill => unsafe { read_packed!(*pip, src_wire) },
                Downhill => unsafe { read_packed!(*pip, dst_wire) },
            };
            tile_wire_name(chipdb, &tt.wires.get()[far as usize]).to_owned()
        })
        .collect()
}

fn pin_name(chipdb: &ChipDb, pin: &BelPinPod) -> String {
    let (name, _, _) = chipdb.bel_pin_fields(pin);
    chipdb
        .constid_str(name)
        .expect("a pin has a name")
        .to_owned()
}

fn cell_named(ctx: &Context, name: &str) -> CellId {
    ctx.design
        .cell_by_name(ctx.id(name))
        .expect("the design has the cell")
}

fn count_by<'a>(names: impl Iterator<Item = &'a str>) -> BTreeMap<&'a str, usize> {
    names.fold(BTreeMap::new(), |mut counts, name| {
        *counts.entry(name).or_default() += 1;
        counts
    })
}

/// Reject the given bels through the arch validity rule.
fn reject_bels(ctx: &mut Context, bels: impl Iterator<Item = BelId>) {
    let rejected: HashSet<BelId> = bels.collect();
    ctx.set_validity_check(Arc::new(move |_: &Context, bel: BelId| {
        !rejected.contains(&bel)
    }));
}

fn find_constid(chipdb: &ChipDb, name: &str) -> i32 {
    let total = chipdb.extra_constids().len() as i32;
    (0..total)
        .find(|&i| chipdb.constid_str(i) == Some(name))
        .unwrap_or_else(|| panic!("{name} constid should exist"))
}

fn all_wire_names<'a>(chipdb: &'a ChipDb, tt: &TileTypePod) -> Vec<&'a str> {
    tt.wires
        .get()
        .iter()
        .map(|w| tile_wire_name(chipdb, w))
        .collect()
}

#[test]
fn load_example_chipdb() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    assert_eq!(chipdb.name(), "EX1");
    assert_eq!(chipdb.uarch(), "example");
    assert_eq!(chipdb.width(), 10);
    assert_eq!(chipdb.height(), 10);
    assert_eq!(chipdb.num_tiles(), 100);
}

#[test]
fn chipdb_magic_and_version() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    assert_eq!(chipdb.chip_magic(), 0x00ca7ca7_u32 as i32);
    assert!(chipdb.chip_db_version() > 0);
}

#[test]
fn enumerate_bels_exact_counts() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let expected = BTreeMap::from([
        ("LUT6", 56 * 8),
        ("DFF", 56 * 8),
        ("IOB", 32 * 2),
        ("BRAM_512X16", 8),
        ("GND_DRV", 4),
        ("VCC_DRV", 4),
    ]);
    assert_eq!(
        count_by(chipdb.bels().map(|bel| chipdb.bel_type(bel))),
        expected
    );
}

#[test]
fn bel_names_are_meaningful() {
    let ctx = common::make_example_context();
    let bel = ctx.bels().next().unwrap();
    let name = bel.name();
    let btype = bel.bel_type();
    assert_ne!(name, "");
    assert_ne!(name, "<unknown>");
    assert_ne!(btype, "");
    assert_ne!(btype, "<unknown>");
}

#[test]
fn bind_lut6_to_bel() {
    let mut ctx = common::make_example_context();
    ctx.populate_bel_buckets();

    let cell_type = ctx.id("LUT6");
    let cell_name = ctx.id("test_lut");
    ctx.design.add_cell(cell_name, cell_type);
    let cell_idx = ctx.design.cell_by_name(cell_name).unwrap();

    let lut_bel = find_bel(&ctx, "LUT6");
    assert!(ctx.bind_bel(lut_bel, cell_idx, PlaceStrength::Placer));

    let cell_view = ctx.cell(cell_idx);
    assert_eq!(cell_view.bel_id(), Some(lut_bel));

    let bel_view = ctx.bel(lut_bel);
    assert!(!bel_view.is_available());
}

#[test]
fn bind_and_unbind_bel() {
    let mut ctx = common::make_example_context();

    let cell_type = ctx.id("LUT6");
    let cell_name = ctx.id("test_lut");
    ctx.design.add_cell(cell_name, cell_type);
    let cell_idx = ctx.design.cell_by_name(cell_name).unwrap();

    let lut_bel = find_bel(&ctx, "LUT6");
    assert!(ctx.bind_bel(lut_bel, cell_idx, PlaceStrength::Placer));
    ctx.unbind_bel(lut_bel);

    assert!(ctx.bel(lut_bel).is_available());
    assert!(ctx.cell(cell_idx).bel_id().is_none());
}

#[test]
fn double_bind_fails() {
    let mut ctx = common::make_example_context();

    let cell_type = ctx.id("LUT6");
    let name_a = ctx.id("cell_a");
    let name_b = ctx.id("cell_b");
    ctx.design.add_cell(name_a, cell_type);
    ctx.design.add_cell(name_b, cell_type);
    let cell_a = ctx.design.cell_by_name(name_a).unwrap();
    let cell_b = ctx.design.cell_by_name(name_b).unwrap();

    let lut_bel = find_bel(&ctx, "LUT6");
    assert!(ctx.bind_bel(lut_bel, cell_a, PlaceStrength::Placer));
    assert!(!ctx.bind_bel(lut_bel, cell_b, PlaceStrength::Placer));
}

#[rstest]
fn bel_pin_wire_resolves(
    #[values(("LUT6", "F"), ("DFF", "D"), ("DFF", "CLK"), ("DFF", "Q"))] pin: (&str, &str),
) {
    let ctx = common::make_example_context();
    let (bel_type, port) = pin;
    let pin = BelPin::new(find_bel(&ctx, bel_type), ctx.id(port));
    assert!(ctx.bel_pin_wire(pin).is_some());
}

#[test]
fn pip_src_dst_wires_are_valid() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();

    let pips: Vec<_> = chipdb.pips().take(100).collect();
    assert_eq!(pips.len(), 100, "chipdb should have at least 100 PIPs");

    for pip in pips {
        let src = chipdb.pip_src_tile_wire(pip);
        let dst = chipdb.pip_dst_tile_wire(pip);
        assert_eq!(src.tile(), pip.tile());
        assert_eq!(dst.tile(), pip.tile());
        let tt = chipdb.tile_type(pip.tile());
        assert!((src.index() as usize) < tt.wires.get().len());
        assert!((dst.index() as usize) < tt.wires.get().len());
        assert_eq!(chipdb.pip_src_wire(pip), chipdb.canonical_wire(src));
        assert_eq!(chipdb.pip_dst_wire(pip), chipdb.canonical_wire(dst));
    }
}

#[test]
fn wire_names_are_valid() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();

    let logic_tile = find_tile(chipdb, "LOGIC");
    let tt = chipdb.tile_type(logic_tile);
    for wire_idx in 0..tt.wires.get().len().min(5) {
        let wire_id = eisenjoch::chipdb::WireId::new(logic_tile, wire_idx as i32);
        let name = chipdb.wire_name(wire_id);
        assert_ne!(name, "");
        assert_ne!(name, "<unknown>");
    }
}

#[test]
fn tile_names_and_types() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();

    let corner = chipdb.tile_by_xy(0, 0);
    assert_eq!(chipdb.tile_type_name(corner), "NULL");

    let edge = chipdb.tile_by_xy(0, 1);
    assert_eq!(chipdb.tile_type_name(edge), "IO");

    let interior = chipdb.tile_by_xy(1, 1);
    assert_eq!(chipdb.tile_type_name(interior), "LOGIC");

    let bram_row = 7;
    let bram = chipdb.tile_by_xy(1, bram_row);
    assert_eq!(chipdb.tile_type_name(bram), "BRAM");

    let name = chipdb.tile_name(interior);
    assert!(
        name.contains("X1Y1"),
        "tile name should contain coordinates, got: {name}"
    );
}

#[test]
fn tile_xy_roundtrip() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();

    for y in 0..chipdb.height() {
        for x in 0..chipdb.width() {
            let tile = chipdb.tile_by_xy(x, y);
            let (rx, ry) = chipdb.tile_xy(tile);
            assert_eq!((rx, ry), (x, y));
        }
    }
}

#[test]
fn bel_buckets_contain_expected_types() {
    let mut ctx = common::make_example_context();
    ctx.populate_bel_buckets();

    let buckets = ctx.bel_buckets();
    let bucket_names: Vec<&str> = buckets.iter().map(|b| ctx.name_of(*b)).collect();

    assert!(bucket_names.contains(&"LUT6"), "should have LUT6 bucket");
    assert!(bucket_names.contains(&"DFF"), "should have DFF bucket");
    assert!(bucket_names.contains(&"IOB"), "should have IOB bucket");
    assert!(
        bucket_names.contains(&"BRAM_512X16"),
        "should have BRAM bucket"
    );
}

#[test]
fn bels_for_bucket_returns_correct_types() {
    let mut ctx = common::make_example_context();
    ctx.populate_bel_buckets();

    let lut6_bucket = ctx.id("LUT6");
    for bel in ctx.bels_for_bucket(lut6_bucket) {
        assert_eq!(bel.bel_type(), "LUT6");
    }
}

#[test]
fn bel_loc_matches_tile_xy() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();

    for bel_id in chipdb.bels().take(50) {
        let loc = chipdb.bel_loc(bel_id);
        let (tx, ty) = chipdb.tile_xy(bel_id.tile());
        assert_eq!(loc.x, tx);
        assert_eq!(loc.y, ty);
    }
}

#[rstest]
#[case::small(4, 42, 5)]
#[case::medium(16, 99, 10)]
fn heap_places_every_cell_on_its_own_bel(
    #[case] cells: usize,
    #[case] seed: u64,
    #[case] max_iterations: usize,
) {
    let mut ctx = common::make_example_context_with_cells(cells);
    let cfg = PlacerHeapCfg {
        seed,
        max_iterations,
        ..PlacerHeapCfg::default()
    };
    place_heap(&mut ctx, &cfg).expect("HeAP should succeed on example chipdb");

    let mut placed = HashSet::new();
    for cell in ctx.cells().filter(|cell| cell.is_alive()) {
        let bel = cell.bel_id().expect("cell should be placed");
        assert!(placed.insert(bel), "each cell should be on a unique BEL");
    }
    assert_eq!(placed.len(), cells);
}

#[test]
fn speed_grades_present() {
    let ctx = common::make_example_context();
    assert!(
        ctx.chipdb().num_speed_grades() > 0,
        "should have speed grade data"
    );
}

#[test]
fn pip_timing_data_exists() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let sg = chipdb.speed_grade(0).expect("should have speed grade 0");

    let mut with_timing = 0;
    for pip in chipdb.pips().take(200) {
        if chipdb.pip_timing(sg, pip).is_some() {
            with_timing += 1;
        }
    }
    assert!(with_timing > 0, "some PIPs should have timing data");
}

#[test]
fn exact_tile_type_counts() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let expected = BTreeMap::from([("NULL", 4), ("IO", 32), ("LOGIC", 56), ("BRAM", 8)]);
    let types = (0..chipdb.num_tiles()).map(|tile| chipdb.tile_type_name(tile));
    assert_eq!(count_by(types), expected);
}

#[rstest]
#[case::lut6("LUT6", &[("F", 1), ("I[0]", 0), ("I[1]", 0), ("I[2]", 0), ("I[3]", 0), ("I[4]", 0), ("I[5]", 0)])]
#[case::dff("DFF", &[("CLK", 0), ("D", 0), ("Q", 1)])]
#[case::iob("IOB", &[("I", 0), ("O", 1), ("PAD", 2), ("T", 0)])]
fn bel_pin_directions(#[case] bel_type: &str, #[case] expected: &[(&str, i32)]) {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let mut pins: Vec<(String, i32)> = chipdb
        .bel_info(find_bel(&ctx, bel_type))
        .pins
        .get()
        .iter()
        .map(|pin| (pin_name(chipdb, pin), chipdb.bel_pin_fields(pin).2))
        .collect();
    pins.sort();
    let expected: Vec<_> = expected.iter().map(|&(n, d)| (n.to_owned(), d)).collect();
    assert_eq!(pins, expected);
}

#[rstest]
#[case::lut_input("L0_I0", Uphill, &["SWITCH"])]
#[case::lut_output("L0_O", Downhill, &["SWITCH"])]
#[case::ff_data("L0_D", Uphill, &["L0_O", "L0_I5"])]
#[case::neighbours("SWITCH0", Uphill, &["N", "NE", "E", "SE", "S", "SW", "W", "NW"])]
#[case::constants("SWITCH0", Uphill, &["GND", "VCC"])]
fn logic_tile_pips_reach(
    #[case] wire: &str,
    #[case] side: PipSide,
    #[case] expected_prefixes: &[&str],
) {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let tt = chipdb.tile_type(find_tile(chipdb, "LOGIC"));
    let names = far_wire_names(chipdb, tt, find_wire_in_tile(chipdb, tt, wire), side);
    for prefix in expected_prefixes {
        assert!(
            names.iter().any(|name| name.starts_with(prefix)),
            "{wire} should have a {side:?} pip to {prefix}*, got: {names:?}"
        );
    }
}

#[test]
fn wire_pips_uphill_downhill_consistency() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();

    let logic_tile = find_tile(chipdb, "LOGIC");
    let tt = chipdb.tile_type(logic_tile);

    for (pip_idx, pip) in tt.pips.get().iter().enumerate() {
        let src_wire_idx: i32 = unsafe { read_packed!(*pip, src_wire) };
        let dst_wire_idx: i32 = unsafe { read_packed!(*pip, dst_wire) };

        let dst_wire = &tt.wires.get()[dst_wire_idx as usize];
        let uphill_contains = dst_wire
            .pips_uphill
            .get()
            .iter()
            .any(|&idx| idx as usize == pip_idx);
        assert!(
            uphill_contains,
            "PIP {pip_idx} ({src_wire_idx}→{dst_wire_idx}) not found in dst wire pips_uphill"
        );

        let src_wire = &tt.wires.get()[src_wire_idx as usize];
        let downhill_contains = src_wire
            .pips_downhill
            .get()
            .iter()
            .any(|&idx| idx as usize == pip_idx);
        assert!(
            downhill_contains,
            "PIP {pip_idx} ({src_wire_idx}→{dst_wire_idx}) not found in src wire pips_downhill"
        );
    }
}

#[test]
fn bel_pin_wires_have_bel_pin_refs() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();

    let logic_tile = find_tile(chipdb, "LOGIC");
    let tt = chipdb.tile_type(logic_tile);

    for (bel_idx, bel_data) in tt.bels.get().iter().enumerate() {
        for pin in bel_data.pins.get() {
            let (pin_name_id, wire_idx, _dir) = chipdb.bel_pin_fields(pin);
            let wire = &tt.wires.get()[wire_idx as usize];
            let has_back_ref = wire.bel_pins.get().iter().any(|bp_ref| {
                let ref_bel: i32 = unsafe { read_packed!(*bp_ref, bel) };
                let ref_pin: i32 = unsafe { read_packed!(*bp_ref, pin) };
                ref_bel as usize == bel_idx && ref_pin == pin_name_id
            });
            let pin_name = chipdb.constid_str(pin_name_id).unwrap_or("?");
            let bel_name_id: i32 = unsafe { read_packed!(*bel_data, name) };
            let bel_name = chipdb.constid_str(bel_name_id).unwrap_or("?");
            assert!(
                has_back_ref,
                "wire {wire_idx} should have bel_pin_ref back to BEL {bel_name} pin {pin_name}"
            );
        }
    }
}

#[test]
fn lut6_combinational_delays() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let sg = chipdb.speed_grade(0).unwrap();

    let lut6_id = find_constid(chipdb, "LUT6");
    let f_id = find_constid(chipdb, "F");
    let type_idx = chipdb
        .cell_timing_index(sg, lut6_id)
        .expect("LUT6 should have timing data");

    let expected_delays = [
        (150, "I[0]"),
        (165, "I[1]"),
        (180, "I[2]"),
        (195, "I[3]"),
        (210, "I[4]"),
        (225, "I[5]"),
    ];
    for (expected_ps, pin_name) in &expected_delays {
        let pin_id = find_constid(chipdb, pin_name);
        let delay = chipdb
            .cell_delay(sg, type_idx, pin_id, f_id)
            .unwrap_or_else(|| panic!("LUT6 should have {pin_name}->F delay"));

        assert_eq!(
            delay.max_delay(),
            *expected_ps,
            "LUT6 {pin_name}->F delay should be {expected_ps}ps"
        );
    }
}

#[test]
fn dff_register_timing() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let sg = chipdb.speed_grade(0).unwrap();

    let dff_id = find_constid(chipdb, "DFF");
    let d_id = find_constid(chipdb, "D");
    let q_id = find_constid(chipdb, "Q");

    let type_idx = chipdb
        .cell_timing_index(sg, dff_id)
        .expect("DFF should have timing data");

    let d_arcs = chipdb
        .cell_reg_arcs(sg, type_idx, d_id)
        .expect("DFF D pin should have register arcs");
    assert!(!d_arcs.is_empty(), "DFF D should have setup/hold arcs");

    let d_arc_info = ChipDb::reg_arc_info(&d_arcs[0]);
    assert_eq!(
        d_arc_info.edge,
        ClockEdge::Rising,
        "DFF should be rising edge"
    );
    assert_eq!(d_arc_info.setup.max_delay, 150, "DFF setup should be 150ps");
    assert_eq!(d_arc_info.hold.max_delay, 25, "DFF hold should be 25ps");

    let q_arcs = chipdb
        .cell_reg_arcs(sg, type_idx, q_id)
        .expect("DFF Q pin should have register arcs");
    assert!(!q_arcs.is_empty(), "DFF Q should have clk-to-Q arcs");

    let q_arc_info = ChipDb::reg_arc_info(&q_arcs[0]);
    assert_eq!(q_arc_info.edge, ClockEdge::Rising);
    assert_eq!(
        q_arc_info.clock_to_q.max_delay(),
        200,
        "DFF clk-to-Q should be 200ps"
    );
}

#[test]
fn pip_timing_values_match_generator() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let sg = chipdb.speed_grade(0).unwrap();

    let logic_tile = find_tile(chipdb, "LOGIC");
    let tt = chipdb.tile_type(logic_tile);

    let mut seen_delays = HashSet::new();
    for (pip_idx, _pip) in tt.pips.get().iter().enumerate() {
        let pip_id = eisenjoch::chipdb::PipId::new(logic_tile, pip_idx as i32);
        if let Some(pip_tmg) = chipdb.pip_timing(sg, pip_id) {
            let int_delay = unsafe { read_packed!(*pip_tmg, int_delay) };
            seen_delays.insert(int_delay.slow_max);
        }
    }

    assert!(
        seen_delays.contains(&80),
        "should find SWINPUT delay of 80ps, got: {seen_delays:?}"
    );
    assert!(
        seen_delays.contains(&120),
        "should find SWNEIGH delay of 120ps, got: {seen_delays:?}"
    );
}

#[test]
fn logic_tile_wire_count() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let logic_tile = find_tile(chipdb, "LOGIC");
    let tt = chipdb.tile_type(logic_tile);

    let wire_count = tt.wires.get().len();
    assert!(
        wire_count > 100,
        "LOGIC tile should have many wires (switch matrix), got {wire_count}"
    );

    let wire_names = all_wire_names(chipdb, tt);
    for expected in &["L0_I0", "L7_Q", "CLK", "SWITCH0", "GND", "VCC", "N0"] {
        assert!(wire_names.contains(expected), "should have {expected} wire");
    }
}

#[test]
fn bram_tile_has_expected_bel_pins() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let bram_bel = find_bel(&ctx, "BRAM_512X16");
    let bel_info = chipdb.bel_info(bram_bel);

    let pin_count = bel_info.pins.get().len();
    assert_eq!(
        pin_count, 53,
        "BRAM should have 53 pins (CLK + 9WA + 9RA + 2WE + 16DI + 16DO)"
    );

    let mut input_count = 0;
    let mut output_count = 0;
    for pin in bel_info.pins.get() {
        let (_name_id, _wire, dir) = chipdb.bel_pin_fields(pin);
        match dir {
            0 => input_count += 1,
            1 => output_count += 1,
            _ => {}
        }
    }
    assert_eq!(input_count, 37, "BRAM should have 37 input pins");
    assert_eq!(output_count, 16, "BRAM should have 16 output pins");
}

#[test]
fn all_bel_pin_wires_resolve() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();
    let mut total_pins = 0;

    for bel_id in chipdb.bels() {
        let bel_info = chipdb.bel_info(bel_id);
        for pin in bel_info.pins.get() {
            let (name_id, wire_idx, _dir) = chipdb.bel_pin_fields(pin);
            let tt = chipdb.tile_type(bel_id.tile());
            assert!(
                (wire_idx as usize) < tt.wires.get().len(),
                "BEL pin wire index {} out of range for tile {}",
                wire_idx,
                bel_id.tile()
            );

            let pin_name = chipdb.constid_str(name_id).unwrap_or("?");
            let port = ctx.id(pin_name);
            let bp = BelPin::new(bel_id, port);
            assert!(
                ctx.bel_pin_wire(bp).is_some(),
                "bel_pin_wire should resolve for BEL {} pin {}",
                chipdb.bel_name(bel_id),
                pin_name
            );
            total_pins += 1;
        }
    }
    assert!(
        total_pins > 1000,
        "should check many pins, got {total_pins}"
    );
}

#[test]
fn utilization_report_empty_design() {
    let ctx = common::make_example_context();
    let report = ctx.utilization_report();

    assert_eq!(report.total_cells, 0);
    assert_eq!(report.total_nets, 0);
    assert_eq!(report.placed_cells, 0);

    let bram_row = report.rows.iter().find(|r| r.resource == "BRAM_512X16");
    assert!(bram_row.is_some(), "should list BRAM resource type");
    assert_eq!(bram_row.unwrap().available, 8);
    assert_eq!(bram_row.unwrap().used, 0);
}

#[test]
fn utilization_report_with_cells() {
    let ctx = common::make_example_context_with_cells(10);
    let report = ctx.utilization_report();

    assert_eq!(report.total_cells, 10);
    assert_eq!(report.placed_cells, 0, "cells not yet placed");

    let lut_row = report.rows.iter().find(|r| r.resource == "LUT6").unwrap();
    assert_eq!(lut_row.used, 10);
    assert_eq!(
        lut_row.available, 448,
        "10x10 grid has 56 LOGIC tiles * 8 LUTs"
    );
}

#[test]
fn utilization_report_after_placement() {
    let mut ctx = common::make_example_context_with_cells(4);
    let cfg = PlacerHeapCfg {
        seed: 42,
        ..PlacerHeapCfg::default()
    };
    place_heap(&mut ctx, &cfg).expect("placement should succeed");

    let report = ctx.utilization_report();
    assert_eq!(report.total_cells, 4);
    assert_eq!(report.placed_cells, 4, "all cells should be placed");

    let lut_row = report.rows.iter().find(|r| r.resource == "LUT6").unwrap();
    assert!(lut_row.percent() < 1.0, "4/448 is under 1%");
}

#[test]
fn utilization_report_format() {
    let ctx = common::make_example_context_with_cells(10);
    let report = ctx.utilization_report();
    let text = report.to_string();

    assert!(text.contains("Resource Utilization"));
    assert!(text.contains("LUT6"));
    assert!(text.contains("10"));
    assert!(text.contains("448"));
}

#[test]
fn clock_wire_exists_in_every_tile() {
    let ctx = common::make_example_context();
    let chipdb = ctx.chipdb();

    for tile in 0..chipdb.num_tiles() {
        let tt = chipdb.tile_type(tile);
        let has_clk = tt
            .wires
            .get()
            .iter()
            .any(|w| tile_wire_name(chipdb, w) == "CLK");
        assert!(
            has_clk,
            "tile {} ({}) should have CLK wire",
            tile,
            chipdb.tile_type_name(tile)
        );
    }
}

/// LUT6 BELs of one LOGIC tile where the driver's F reaches each consumer's I[0]
/// through a single SWITCH wire of the staggered switch matrix.
fn find_routable_lut6_bels(ctx: &Context) -> (BelId, Vec<BelId>) {
    let chipdb = ctx.chipdb();
    let logic_tile = find_tile(chipdb, "LOGIC");

    let mut lut6_bels: Vec<BelId> = chipdb
        .bels()
        .filter(|&bel| bel.tile() == logic_tile && chipdb.bel_type(bel) == "LUT6")
        .collect();
    lut6_bels.sort_by_key(|b| b.index());

    let f_port = ctx.id("F");
    let i0_port = ctx.id("I[0]");
    for &driver_bel in &lut6_bels {
        let src_wire = match ctx.bel_pin_wire(BelPin::new(driver_bel, f_port)) {
            Some(w) => w.id(),
            None => continue,
        };
        let mut reachable = Vec::new();
        for &consumer_bel in &lut6_bels {
            if consumer_bel == driver_bel {
                continue;
            }
            let sink_wire = match ctx.bel_pin_wire(BelPin::new(consumer_bel, i0_port)) {
                Some(w) => w.id(),
                None => continue,
            };
            let graph = chipdb.routing_graph();
            let in_tile = |arc: &PipArc| arc.pip.tile() == logic_tile;
            let reachable_via_switch = graph.downhill_of(src_wire).filter(in_tile).any(|arc| {
                let mut onward = graph.downhill_of(graph.wire(arc.node)).filter(in_tile);
                onward.any(|arc| arc.node == graph.node(sink_wire))
            });
            if reachable_via_switch {
                reachable.push(consumer_bel);
            }
        }
        if !reachable.is_empty() {
            return (driver_bel, reachable);
        }
    }
    panic!("could not find any routable LUT6 driver->consumer pair in a single tile");
}

#[derive(Clone, Copy)]
enum Entry {
    Net,
    Nets,
    All,
}

#[rstest]
#[case::route_net(2, Entry::Net)]
#[case::route_nets(4, Entry::Nets)]
#[case::route(4, Entry::All)]
fn router_entry_points_route_the_net(#[case] cells: usize, #[case] entry: Entry) {
    let mut ctx = common::make_example_context_with_cells(cells);
    let (driver_bel, consumers) = find_routable_lut6_bels(&ctx);
    let bels = std::iter::once(driver_bel).chain(consumers);
    for (i, bel) in bels.take(cells).enumerate() {
        let cell = cell_named(&ctx, &format!("cell_{i}"));
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Placer));
    }

    let cfg = NRouteCfg::default();
    let net = ctx.design.net_by_name(ctx.id("net_0")).unwrap();
    match entry {
        Entry::Net => NRoute.route_net(&mut ctx, &cfg, net),
        Entry::Nets => NRoute.route_nets(&mut ctx, &cfg, &[net]),
        Entry::All => NRoute.route(&mut ctx, &cfg),
    }
    .expect("routing should succeed");

    let wires = ctx.net(net).wires().len();
    assert!(
        wires >= 2,
        "a routed net has source and sink wires, got {wires}"
    );
}

/// The legalizer must honour an installed arch validity rule: banned bels push
/// every cell elsewhere.
#[rstest]
fn sorted_legalize_honours_the_arch_validity_rule(#[values(0, 2)] banned_bel_count: usize) {
    let mut ctx = common::make_example_context();
    let lut6 = ctx.id("LUT6");

    let cells: Vec<_> = (0..2)
        .map(|i| ctx.design.add_cell(ctx.id(&format!("vlut{i}")), lut6))
        .collect();
    ctx.populate_bel_buckets();

    let bels: Vec<BelId> = ctx.bels_for_bucket(lut6).map(|b| b.id()).collect();
    assert!(
        bels.len() > banned_bel_count + 2,
        "need spare bels for the test"
    );

    let nearest_the_target = bels.iter().copied().take(banned_bel_count);
    reject_bels(&mut ctx, nearest_the_target);

    let type_aware = TypeAwarePlacement::build(&ctx, 0, 0);
    let xs = vec![0.0; cells.len()];
    let ys = vec![0.0; cells.len()];
    sorted_legalize(&mut ctx, &cells, &xs, &ys, &type_aware)
        .unwrap_or_else(|e| panic!("banned_bel_count={banned_bel_count}: legalize failed: {e}"));

    for &c in &cells {
        let bel = ctx.design.cell(c).bel.expect("cell must be placed");
        assert!(
            ctx.is_bel_location_valid(bel),
            "banned_bel_count={banned_bel_count}: cell landed on a bel the arch rejects"
        );
    }
}

#[test]
fn pin_access_legalization_uses_the_dedicated_lut_to_ff_pip() {
    let mut ctx = common::make_example_context();
    let design = r#"{"modules":{"top":{"ports":{},"cells":{
        "driver":{"type":"LUT6","port_directions":{"F":"output"},"connections":{"F":[2]}},
        "sink":{"type":"DFF","port_directions":{"D":"input"},"connections":{"D":[2]}}
    },"netnames":{"link":{"bits":[2]}}}}}"#;
    ctx.design = eisenjoch::frontend::parse_json(design, &ctx.id_pool).unwrap();
    ctx.populate_bel_buckets();
    let driver = cell_named(&ctx, "driver");
    let sink = cell_named(&ctx, "sink");
    let z_after_the_first_slice = 4;
    let lut = ctx
        .bels_for_bucket(ctx.id("LUT6"))
        .find(|b| b.loc().z == z_after_the_first_slice)
        .unwrap();
    let loc = lut.loc();
    let bel = lut.id();
    assert!(ctx.bind_bel(bel, driver, PlaceStrength::Fixed));
    legalize(
        &mut ctx,
        &[sink],
        &[f64::from(loc.x)],
        &[f64::from(loc.y)],
        "pin_access",
    )
    .unwrap();
    let ff = ctx.cell(sink).bel().unwrap();
    assert_eq!(
        (ff.loc().x, ff.loc().y, ff.loc().z),
        (loc.x, loc.y, loc.z + 1)
    );
    let net = ctx.design.net_by_name(ctx.id("link")).unwrap();
    NRoute
        .route_net(&mut ctx, &NRouteCfg::default(), net)
        .unwrap();
    eisenjoch::router::validate::validate_all_routed(&ctx).unwrap();
    assert_eq!(
        ctx.net(net)
            .wires()
            .values()
            .filter(|wire| wire.pip.is_some())
            .count(),
        1
    );
}

#[test]
fn pin_access_separates_launch_wires_of_independent_nets() {
    let mut ctx = common::make_example_context();
    let json = r#"{"modules":{"top":{"ports":{},"cells":{
        "fixed":{"type":"LUT6","port_directions":{"F":"output"},"connections":{"F":[2]}},
        "moving":{"type":"LUT6","port_directions":{"F":"output"},"connections":{"F":[3]}},
        "users":{"type":"LUT6","port_directions":{"I[0]":"input","I[1]":"input"},"connections":{"I[0]":[2],"I[1]":[3]}}
    },"netnames":{}}}}"#;
    ctx.design = eisenjoch::frontend::parse_json(json, &ctx.id_pool).unwrap();
    ctx.populate_bel_buckets();
    let fixed = cell_named(&ctx, "fixed");
    let moving = cell_named(&ctx, "moving");
    let z_sharing_exits_with_the_first_slot = 6;
    let fixed_bel = ctx
        .bels_for_bucket(ctx.id("LUT6"))
        .find(|bel| bel.loc().z == z_sharing_exits_with_the_first_slot)
        .unwrap()
        .id();
    let loc = ctx.bel(fixed_bel).loc();
    assert!(ctx.bind_bel(fixed_bel, fixed, PlaceStrength::Fixed));
    legalize(
        &mut ctx,
        &[moving],
        &[f64::from(loc.x)],
        &[f64::from(loc.y)],
        "pin_access",
    )
    .unwrap();
    let chosen = ctx.cell(moving).bel().unwrap();
    assert_eq!(chosen.id().tile(), fixed_bel.tile());
    let exits = |bel: BelId| {
        let pin = ctx.bel(bel).pin_wire(ctx.id("F")).unwrap().id();
        let exits = ctx.chipdb().routing_graph().downhill_of(pin);
        exits.map(|arc| arc.node).collect::<HashSet<_>>()
    };
    let chosen_exits = exits(chosen.id());
    assert!(!chosen_exits.is_empty());
    assert!(exits(fixed_bel).is_disjoint(&chosen_exits));
}

/// Place `n` LUT6 cells on the first available bels at the given strength.
fn seed_refine_design(ctx: &mut Context, n: usize, strength: PlaceStrength) -> Vec<CellId> {
    let lut6 = ctx.id("LUT6");
    let cells: Vec<CellId> = (0..n)
        .map(|i| ctx.design.add_cell(ctx.id(&format!("rf{i}")), lut6))
        .collect();
    ctx.populate_bel_buckets();
    let bels: Vec<BelId> = ctx.bels_for_bucket(lut6).map(|b| b.id()).collect();
    assert!(bels.len() >= n, "fixture needs at least {n} bels");
    for (i, &c) in cells.iter().enumerate() {
        assert!(ctx.bind_bel(bels[i], c, strength), "bind failed");
    }
    cells
}

/// Refinement moves exactly the cells nextpnr would: those bound at or below STRONG.
#[test]
fn refine_moves_only_cells_at_or_below_strong() {
    let cases = [
        (PlaceStrength::Weak, true),
        (PlaceStrength::Strong, true),
        (PlaceStrength::Placer, false),
        (PlaceStrength::Fixed, false),
        (PlaceStrength::Locked, false),
        (PlaceStrength::User, false),
    ];
    for (strength, movable) in cases {
        let mut ctx = common::make_example_context();
        let cells = seed_refine_design(&mut ctx, 4, strength);
        let before: Vec<_> = cells.iter().map(|&c| ctx.design.cell(c).bel).collect();

        let stats = refine_placement(&mut ctx, &RefineCfg::default())
            .unwrap_or_else(|e| panic!("{strength}: refine failed: {e}"));

        assert_eq!(
            stats.autoplaced,
            if movable { cells.len() } else { 0 },
            "{strength}: wrong number of cells offered to the refiner",
        );
        if !movable {
            let after: Vec<_> = cells.iter().map(|&c| ctx.design.cell(c).bel).collect();
            assert_eq!(before, after, "{strength}: a pinned cell was moved");
        }
    }
}

/// Every move is checked against the arch, so no cell may end up on a bel the
/// rule rejects -- including the bel a swap partner is pushed onto.
#[rstest]
fn refine_never_lands_a_cell_on_an_arch_rejected_bel(#[values(0, 3)] banned_bel_count: usize) {
    let mut ctx = common::make_example_context();
    let cells = seed_refine_design(&mut ctx, 4, PlaceStrength::Weak);

    let lut6 = ctx.id("LUT6");
    let all: Vec<BelId> = ctx.bels_for_bucket(lut6).map(|b| b.id()).collect();
    let free_bels = all.iter().rev().copied().take(banned_bel_count);
    reject_bels(&mut ctx, free_bels);

    refine_placement(&mut ctx, &RefineCfg::default())
        .unwrap_or_else(|e| panic!("banned_bel_count={banned_bel_count}: refine failed: {e}"));

    for &c in &cells {
        let bel = ctx.design.cell(c).bel.expect("cell must stay placed");
        assert!(
            ctx.is_bel_location_valid(bel),
            "banned_bel_count={banned_bel_count}: refinement left a cell on a rejected bel",
        );
    }
}
