use std::mem;

use himbaechel_chipdb::chipdb::testutil::{
    make_test_chipdb, make_test_chipdb_with_rc, make_test_chipdb_with_wire_rc, PipRc,
    SyntheticChipDbBuilder, SyntheticWireRc,
};
use himbaechel_chipdb::chipdb::*;
use rstest::rstest;

#[test]
fn a_database_has_a_header() {
    let db = make_test_chipdb();
    assert_eq!((db.chip_magic(), db.chip_db_version()), (CHIPDB_MAGIC, 6));
    assert_eq!((db.width(), db.height(), db.num_tiles()), (2, 2, 4));
    assert_eq!((db.name(), db.uarch()), ("test_chip", "test_uarch"));
}

#[rstest]
#[case(0, (0, 0))]
#[case(1, (1, 0))]
#[case(2, (0, 1))]
#[case(3, (1, 1))]
fn tiles_are_numbered_row_by_row(#[case] tile: i32, #[case] (x, y): (i32, i32)) {
    let db = make_test_chipdb();
    assert_eq!(db.tile_xy(tile), (x, y));
    assert_eq!(db.tile_by_xy(x, y), tile);
    assert_eq!(db.rel_tile(0, x, y), tile);
    assert_eq!(db.rel_tile(tile, 0, 0), tile);
    assert_eq!(
        (db.tile_type_index(tile), db.tile_shape_index(tile)),
        (0, 0)
    );
}

#[test]
fn iteration_visits_every_item() {
    let db = make_test_chipdb();
    let bels: Vec<_> = db.bels().collect();
    assert_eq!(bels, [0, 1, 2, 3].map(|tile| BelId::new(tile, 0)));
    assert_eq!((db.wires().count(), db.pips().count()), (8, 4));
}

#[rstest]
#[case(BelId::new(0, 0), Loc::new(0, 0, 0))]
#[case(BelId::new(1, 0), Loc::new(1, 0, 0))]
#[case(BelId::new(2, 0), Loc::new(0, 1, 0))]
#[case(BelId::new(3, 0), Loc::new(1, 1, 0))]
fn a_bel_has_a_name_a_type_and_a_place(#[case] bel: BelId, #[case] loc: Loc) {
    let db = make_test_chipdb();
    assert_eq!((db.bel_name(bel), db.bel_type(bel)), ("LUT0", "LUT6"));
    assert_eq!(db.bel_loc(bel), loc);
}

#[test]
fn a_pip_joins_two_wires_of_its_tile() {
    let db = make_test_chipdb();
    let pip = PipId::new(0, 0);
    assert_eq!(db.pip_src_wire(pip), WireId::new(0, 0));
    assert_eq!(db.pip_dst_wire(pip), WireId::new(0, 1));
    assert_eq!(db.pip_timing_index(pip), 0);
}

#[test]
fn a_wire_lists_its_pips_and_bel_pins() {
    let db = make_test_chipdb();
    let source = db.wire_info(WireId::new(0, 0));
    assert_eq!({ source.flags }, 0);
    assert_eq!(source.pips_downhill.get(), [0]);
    assert!(source.pips_uphill.is_empty());
    let bels: Vec<_> = source.bel_pins.get().iter().map(|pin| pin.bel).collect();
    assert_eq!(bels, [0]);
    assert_eq!(db.wire_info(WireId::new(0, 1)).pips_uphill.get(), [0]);
    assert!(db.node_ref(WireId::new(0, 0)).is_none());
}

#[test]
fn a_bel_lists_its_pins() {
    let db = make_test_chipdb();
    let pins = db.bel_info(BelId::new(0, 0)).pins.get().iter();
    let ends: Vec<_> = pins.map(|pin| (pin.wire, pin.dir)).collect();
    assert_eq!(ends, [(0, 0), (1, 1)]);
}

#[test]
fn too_small_error() {
    assert!(matches!(
        ChipDb::from_bytes(&[0; 2]),
        Err(ChipDbError::TooSmall { size: 2, min }) if min == size_of::<RelPtr<ChipInfoPod>>()
    ));
}

#[rstest]
#[case(0, Some("LOGIC"))]
#[case(1, Some("LUT0"))]
#[case(2, Some("LUT6"))]
#[case(3, Some("I0"))]
#[case(4, Some("W0"))]
#[case(5, Some("LOCAL"))]
#[case(6, Some("W1"))]
#[case(-1, None)]
#[case(100, None)]
fn constid_lookup(#[case] id: i32, #[case] name: Option<&str>) {
    assert_eq!(make_test_chipdb().constid_str(id), name);
}

#[test]
fn a_speed_grade_times_pips_nodes_and_cells() {
    let db = make_test_chipdb();
    assert_eq!(db.num_speed_grades(), 1);
    let speed_grade = db.speed_grade(0).unwrap();
    assert_eq!(speed_grade.pip_classes.len(), 1);
    assert_eq!(speed_grade.node_classes.len(), 1);
    assert_eq!(speed_grade.cell_types.len(), 1);

    let minima = |delay: TimingValue| (delay.fast_min, delay.slow_min);
    let pip = db.pip_timing(speed_grade, PipId::new(0, 0)).unwrap();
    assert_eq!(minima(pip.int_delay), (100, 150));
    let node = db.node_timing(speed_grade, WireId::new(0, 0)).unwrap();
    assert_eq!(minima(node.delay), (50, 75));

    let lut6 = db.constid_for_name("LUT6").unwrap();
    let lut6 = db.cell_timing_index(speed_grade, lut6).unwrap();
    let [pin] = speed_grade.cell_types.get()[lut6].pins.get() else {
        panic!("the LUT has one timed pin");
    };
    let [arc] = pin.comb_arcs.get() else {
        panic!("the pin has one combinational arc");
    };
    assert_eq!(minima(arc.delay), (200, 300));
}

fn relptr<T>(offset: i32) -> RelPtr<T> {
    RelPtr {
        offset,
        ..RelPtr::NULL
    }
}

fn relslice<T>(offset: i32, length: u32) -> RelSlice<T> {
    RelSlice {
        offset,
        length,
        ..RelSlice::EMPTY
    }
}

#[test]
fn relptr_counts_from_its_own_address() {
    #[repr(C, packed)]
    struct Neighbours {
        before: u32,
        back: RelPtr<u32>,
        ahead: RelPtr<u32>,
        after: u32,
    }
    let data = Neighbours {
        before: 42,
        back: relptr(-4),
        ahead: relptr(4),
        after: 0xDEAD_BEEF,
    };
    assert_eq!(unsafe { data.back.get().read_unaligned() }, { data.before });
    assert_eq!(unsafe { data.ahead.get().read_unaligned() }, { data.after });
    let itself = relptr::<i32>(0);
    assert_eq!(itself.get().addr(), (&raw const itself).addr());
}

#[test]
fn relslice_counts_from_its_own_address() {
    #[repr(C, packed)]
    struct ListAndItems {
        slice: RelSlice<u32>,
        values: [u32; 3],
    }
    let data = ListAndItems {
        slice: relslice(size_of::<RelSlice<u32>>() as i32, 3),
        values: [10, 20, 30],
    };
    assert_eq!(data.slice.get(), [10, 20, 30]);
    let empty: RelSlice<u32> = relslice(0, 0);
    assert!(empty.is_empty());
    assert_eq!((empty.len(), empty.get().len()), (0, 0));
}

#[test]
fn only_a_zero_offset_is_null() {
    assert!(relptr::<u8>(0).is_null());
    assert!(!relptr::<u8>(42).is_null());
}

#[test]
fn relative_references_show_their_offsets() {
    let pointer: RelPtr<u8> = relptr(123);
    assert_eq!(format!("{pointer:?}"), "RelPtr(offset=123)");
    let slice: RelSlice<u8> = relslice(10, 5);
    assert_eq!(format!("{slice:?}"), "RelSlice(offset=10, length=5)");
}

fn chipdb_with_known_id_count(count: i32) -> Vec<u8> {
    let mut bytes = SyntheticChipDbBuilder::build_minimal(PipRc::default());
    let field = 4 + size_of::<ChipInfoPod>() + mem::offset_of!(ChipInfoTailPod, extra_constids);
    let offset = i32::from_le_bytes(bytes[field..field + 4].try_into().expect("4 bytes"));
    let known_id_count = (field as i32 + offset) as usize;
    bytes[known_id_count..known_id_count + 4].copy_from_slice(&count.to_le_bytes());
    bytes
}

fn write_chipdb(bytes: &[u8]) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().expect("a temporary file");
    std::fs::write(file.path(), bytes).expect("the file is writable");
    file
}

#[test]
fn known_constids_precede_the_embedded_ones() {
    let bytes = chipdb_with_known_id_count(3);
    let known = parse_constids_inc("// ids\nX(CLK)\n\n  X( RST )\n");
    let file = write_chipdb(&bytes);
    for db in [
        ChipDb::from_bytes_with_known_constids(&bytes, &known),
        ChipDb::load_with_known_constids(file.path(), &known),
    ] {
        let db = db.expect("the known constids fill the ids the file leaves out");
        let names: Vec<_> = (0..4).map(|id| db.constid_str(id)).collect();
        assert_eq!(names, [Some(""), Some("CLK"), Some("RST"), Some("LOGIC")]);
    }
}

#[test]
fn the_uarch_selects_the_known_constids() {
    let bytes = chipdb_with_known_id_count(3);
    let file = write_chipdb(&bytes);
    let constids_of = |uarch: &str| {
        assert_eq!(uarch, "test_uarch");
        parse_constids_inc("X(CLK)\nX(RST)\n")
    };
    for db in [
        ChipDb::from_bytes_with_uarch_constids(&bytes, constids_of),
        ChipDb::load_with_uarch_constids(file.path(), constids_of),
    ] {
        let db = db.expect("the constids of the uarch fill the ids the file leaves out");
        let names: Vec<_> = (0..4).map(|id| db.constid_str(id)).collect();
        assert_eq!(names, [Some(""), Some("CLK"), Some("RST"), Some("LOGIC")]);
    }
}

#[test]
fn a_file_that_embeds_all_but_the_empty_string_needs_no_known_constids() {
    let db = ChipDb::from_bytes(&chipdb_with_known_id_count(1)).unwrap();
    assert_eq!(
        [db.constid_str(0), db.constid_str(1)],
        [Some(""), Some("LOGIC")]
    );
}

#[rstest]
#[case::file_expects_two(3, &[], 2)]
#[case::file_expects_one(2, &["CLK", "RST"], 1)]
#[case::file_embeds_all(0, &["CLK"], 0)]
#[case::file_embeds_all_but_the_empty_string(1, &["CLK"], 0)]
fn a_wrong_number_of_known_constids_is_rejected(
    #[case] count: i32,
    #[case] known: &[&str],
    #[case] expected: i32,
) {
    let known: Vec<String> = known.iter().map(|&name| name.to_owned()).collect();
    let result = ChipDb::from_bytes_with_known_constids(&chipdb_with_known_id_count(count), &known);
    assert!(matches!(
        result,
        Err(ChipDbError::KnownConstidMismatch { db_count, supplied, has_fasm_section: false })
            if db_count == expected && supplied == known.len() as i32
    ));
}

#[test]
fn a_file_loads_like_its_bytes() {
    let bytes = SyntheticChipDbBuilder::build_minimal(PipRc::default());
    let file = write_chipdb(&bytes);
    let counts = |db: &ChipDb| {
        (
            db.num_tiles(),
            db.bels().count(),
            db.wires().count(),
            db.pips().count(),
        )
    };
    let owned = ChipDb::from_bytes(&bytes).expect("loads from bytes");
    let mapped = ChipDb::load(file.path()).expect("loads through mmap");
    assert_eq!(counts(&owned), counts(&mapped));
}

#[rstest]
#[case::by_tile_first(PipId::new(1, 9), PipId::new(2, 0))]
#[case::then_by_index(PipId::new(1, 0), PipId::new(1, 1))]
fn ids_order_by_tile_then_index(#[case] lower: PipId, #[case] higher: PipId) {
    assert!(lower < higher);
}

#[rstest]
#[case::no_rc(PipRc { out_res: 0, node_res: 0, node_cap: 0 }, 150)]
#[case::node_res_without_cap(PipRc { out_res: 0, node_res: 309_800, node_cap: 0 }, 150)]
#[case::long_wire(PipRc { out_res: 2_000, node_res: 309_800, node_cap: 3_000 }, 150 + 470)]
#[case::out_res_only(PipRc { out_res: 1_000_000, node_res: 0, node_cap: 2_000 }, 150 + 2_000)]
fn pip_delay_is_upstream_fast_mode(#[case] rc: PipRc, #[case] expected_ps: i32) {
    let chipdb = make_test_chipdb_with_rc(rc);
    let speed_grade = chipdb
        .speed_grade(0)
        .expect("synthetic chipdb has speed grade DEFAULT");
    assert_eq!(
        chipdb.compute_pip_delay(speed_grade, PipId::new(0, 0)),
        expected_ps
    );
}

#[rstest]
#[case::pip_and_node(TimingClass { pip: 0, node: 0 }, 150 + 470)]
#[case::no_node(TimingClass { pip: 0, node: -1 }, 150)]
#[case::node_past_the_speed_grade(TimingClass { pip: 0, node: 1 }, 150)]
#[case::no_pip(TimingClass { pip: -1, node: 0 }, NOTIONAL_PIP_DELAY)]
#[case::pip_past_the_speed_grade(TimingClass { pip: 1, node: 0 }, NOTIONAL_PIP_DELAY)]
fn a_speed_grade_gives_the_delay_of_a_timing_class(
    #[case] class: TimingClass,
    #[case] expected_ps: i32,
) {
    let chipdb = make_test_chipdb_with_rc(PipRc {
        out_res: 2_000,
        node_res: 309_800,
        node_cap: 3_000,
    });
    let speed_grade = chipdb
        .speed_grade(0)
        .expect("synthetic chipdb has speed grade DEFAULT");
    assert_eq!(speed_grade.class_delay(class), expected_ps);
}

#[rstest]
#[case::timed_node(0)]
#[case::untimed_node(-1)]
fn the_timing_class_of_a_pip_has_its_own_index_and_that_of_its_node(#[case] node: i32) {
    let chipdb = make_test_chipdb_with_wire_rc(SyntheticWireRc {
        driven_node_class: node,
        ..SyntheticWireRc::NONE
    });
    assert_eq!(
        chipdb.timing_class(PipId::new(0, 0)),
        TimingClass { pip: 0, node }
    );
}
