use std::mem;

use himbaechel_chipdb::chipdb::testutil::{
    make_test_chipdb, make_test_chipdb_with_rc, make_test_chipdb_with_wire_rc, PipRc,
    SyntheticChipDbBuilder, SyntheticWireRc,
};
use himbaechel_chipdb::chipdb::*;
use rstest::rstest;

#[test]
fn pod_struct_sizes() {
    assert_eq!(mem::size_of::<RelPtr<u8>>(), 4);
    assert_eq!(mem::size_of::<RelSlice<u8>>(), 8);
    assert_eq!(mem::size_of::<BelPinPod>(), 12);
    assert_eq!(mem::size_of::<BelDataPod>(), 36);
    assert_eq!(mem::size_of::<BelPinRefPod>(), 8);
    assert_eq!(mem::size_of::<TileWireDataPod>(), 48);
    assert_eq!(mem::size_of::<PipDataPod>(), 24);
    assert_eq!(mem::size_of::<RelTileWireRefPod>(), 6);
    assert_eq!(mem::size_of::<NodeShapePod>(), 12);
    assert_eq!(mem::size_of::<GroupDataPod>(), 44);
    assert_eq!(mem::size_of::<TileTypePod>(), 40);
    assert_eq!(mem::size_of::<RelNodeRefPod>(), 6);
    assert_eq!(mem::size_of::<TileRoutingShapePod>(), 12);
    assert_eq!(mem::size_of::<TileInstPod>(), 16);
    assert_eq!(mem::size_of::<PadInfoPod>(), 28);
    assert_eq!(mem::size_of::<PackageInfoPod>(), 16);
    assert_eq!(mem::size_of::<TimingValue>(), 16);
    assert_eq!(mem::size_of::<PipTimingPod>(), 52);
    assert_eq!(mem::size_of::<NodeTimingPod>(), 48);
    assert_eq!(mem::size_of::<CellPinCombArcPod>(), 20);
    assert_eq!(mem::size_of::<CellPinRegArcPod>(), 56);
    assert_eq!(mem::size_of::<CellPinTimingPod>(), 24);
    assert_eq!(mem::size_of::<CellTimingPod>(), 12);
    assert_eq!(mem::size_of::<SpeedGradePod>(), 32);
    assert_eq!(mem::size_of::<ConstIdDataPod>(), 12);
    assert_eq!(mem::size_of::<ChipInfoPod>(), 76);
    assert_eq!(mem::size_of::<ChipInfoTailPod>(), 8);
}

#[test]
fn load_synthetic_chipdb() {
    let db = make_test_chipdb();
    assert_eq!(db.chip_magic(), CHIPDB_MAGIC);
    assert_eq!(db.chip_db_version(), 6);
}

#[test]
fn chip_dimensions() {
    let db = make_test_chipdb();
    assert_eq!(db.width(), 2);
    assert_eq!(db.height(), 2);
    assert_eq!(db.num_tiles(), 4);
}

#[test]
fn chip_name() {
    let db = make_test_chipdb();
    assert_eq!(db.name(), "test_chip");
}

#[test]
fn chip_uarch() {
    let db = make_test_chipdb();
    assert_eq!(db.uarch(), "test_uarch");
}

#[test]
fn tile_xy_mapping() {
    let db = make_test_chipdb();
    assert_eq!(db.tile_xy(0), (0, 0));
    assert_eq!(db.tile_xy(1), (1, 0));
    assert_eq!(db.tile_xy(2), (0, 1));
    assert_eq!(db.tile_xy(3), (1, 1));
}

#[test]
fn tile_by_xy_mapping() {
    let db = make_test_chipdb();
    assert_eq!(db.tile_by_xy(0, 0), 0);
    assert_eq!(db.tile_by_xy(1, 0), 1);
    assert_eq!(db.tile_by_xy(0, 1), 2);
    assert_eq!(db.tile_by_xy(1, 1), 3);
}

#[test]
fn rel_tile_same_position() {
    let db = make_test_chipdb();
    assert_eq!(db.rel_tile(0, 0, 0), 0);
    assert_eq!(db.rel_tile(3, 0, 0), 3);
}

#[test]
fn rel_tile_with_delta() {
    let db = make_test_chipdb();
    assert_eq!(db.rel_tile(0, 1, 0), 1);
    assert_eq!(db.rel_tile(0, 0, 1), 2);
    assert_eq!(db.rel_tile(0, 1, 1), 3);
}

#[test]
fn bel_iteration() {
    let db = make_test_chipdb();
    let bels: Vec<_> = db.bels().collect();
    assert_eq!(bels.len(), 4);
    for (i, bel) in bels.iter().enumerate() {
        assert_eq!(bel.tile(), i as i32);
        assert_eq!(bel.index(), 0);
    }
}

#[test]
fn wire_iteration() {
    let db = make_test_chipdb();
    let wires: Vec<_> = db.wires().collect();
    assert_eq!(wires.len(), 8);
}

#[test]
fn pip_iteration() {
    let db = make_test_chipdb();
    let pips: Vec<_> = db.pips().collect();
    assert_eq!(pips.len(), 4);
}

#[test]
fn bel_info_access() {
    let db = make_test_chipdb();
    let bel = BelId::new(0, 0);
    let loc = db.bel_loc(bel);
    assert_eq!(loc.z, 0);
}

#[test]
fn bel_name_access() {
    let db = make_test_chipdb();
    let bel = BelId::new(0, 0);
    assert_eq!(db.bel_name(bel), "LUT0");
}

#[test]
fn bel_type_access() {
    let db = make_test_chipdb();
    let bel = BelId::new(0, 0);
    assert_eq!(db.bel_type(bel), "LUT6");
}

#[test]
fn bel_loc_access() {
    let db = make_test_chipdb();
    let bel0 = BelId::new(0, 0);
    assert_eq!(db.bel_loc(bel0), Loc::new(0, 0, 0));

    let bel3 = BelId::new(3, 0);
    assert_eq!(db.bel_loc(bel3), Loc::new(1, 1, 0));
}

#[test]
fn pip_info_access() {
    let db = make_test_chipdb();
    let pip = PipId::new(0, 0);
    let src = db.pip_src_wire(pip);
    let dst = db.pip_dst_wire(pip);
    assert_eq!(src.index(), 0);
    assert_eq!(dst.index(), 1);
    assert_eq!(db.pip_timing_index(pip), 0);
}

#[test]
fn pip_src_dst_wire() {
    let db = make_test_chipdb();
    let pip = PipId::new(0, 0);
    let src = db.pip_src_wire(pip);
    let dst = db.pip_dst_wire(pip);
    assert_eq!(src.tile(), 0);
    assert_eq!(src.index(), 0);
    assert_eq!(dst.tile(), 0);
    assert_eq!(dst.index(), 1);
}

#[test]
fn wire_info_access() {
    let db = make_test_chipdb();
    let wire = WireId::new(0, 0);
    assert_eq!(db.wire_flags(wire), 0);
    let info = db.wire_info(wire);
    assert_eq!(info.pips_downhill.len(), 1);
    assert_eq!(info.pips_uphill.len(), 0);
}

#[test]
fn tile_type_index() {
    let db = make_test_chipdb();
    for tile in 0..4 {
        assert_eq!(db.tile_type_index(tile), 0);
    }
}

#[test]
fn tile_inst_access() {
    let db = make_test_chipdb();
    assert_eq!(db.tile_type_index(0), 0);
    assert_eq!(db.tile_shape_index(0), 0);
}

#[test]
fn too_small_error() {
    let bytes = [0u8; 2];
    let result = ChipDb::from_bytes(&bytes);
    assert!(result.is_err());
    match result.unwrap_err() {
        ChipDbError::TooSmall { size, min } => {
            assert_eq!(size, 2);
            assert_eq!(min, mem::size_of::<RelPtr<ChipInfoPod>>());
        }
        e => panic!("unexpected error: {:?}", e),
    }
}

#[test]
fn bel_pins_accessible() {
    let db = make_test_chipdb();
    let bel = BelId::new(0, 0);
    let info = db.bel_info(bel);
    let pins = info.pins.get();
    assert_eq!(pins.len(), 2);
    let (_name, wire, dir) = db.bel_pin_fields(&pins[0]);
    assert_eq!(wire, 0);
    assert_eq!(dir, 0);
    let (_name, wire, dir) = db.bel_pin_fields(&pins[1]);
    assert_eq!(wire, 1);
    assert_eq!(dir, 1);
}

#[test]
fn wire_bel_pins_accessible() {
    let db = make_test_chipdb();
    let wire = WireId::new(0, 0);
    let info = db.wire_info(wire);
    let bel_pins = info.bel_pins.get();
    assert_eq!(bel_pins.len(), 1);
    assert_eq!(db.bel_pin_ref_bel(&bel_pins[0]), 0);
}

#[test]
fn wire_pip_indices_accessible() {
    let db = make_test_chipdb();
    let wire0 = WireId::new(0, 0);
    let info0 = db.wire_info(wire0);
    let downhill = info0.pips_downhill.get();
    assert_eq!(downhill.len(), 1);
    assert_eq!(downhill[0], 0);

    let wire1 = WireId::new(0, 1);
    let info1 = db.wire_info(wire1);
    let uphill = info1.pips_uphill.get();
    assert_eq!(uphill.len(), 1);
    assert_eq!(uphill[0], 0);
}

#[test]
fn all_tile_bels_have_same_info() {
    let db = make_test_chipdb();
    for tile in 0..4 {
        let bel = BelId::new(tile, 0);
        assert_eq!(db.bel_name(bel), "LUT0");
        assert_eq!(db.bel_type(bel), "LUT6");
    }
}

#[test]
fn constid_lookup() {
    let db = make_test_chipdb();
    assert_eq!(db.constid_str(0), Some("LOGIC"));
    assert_eq!(db.constid_str(1), Some("LUT0"));
    assert_eq!(db.constid_str(2), Some("LUT6"));
    assert_eq!(db.constid_str(3), Some("I0"));
    assert_eq!(db.constid_str(4), Some("W0"));
    assert_eq!(db.constid_str(5), Some("LOCAL"));
    assert_eq!(db.constid_str(6), Some("W1"));
    assert_eq!(db.constid_str(-1), None);
    assert_eq!(db.constid_str(100), None);
}

#[test]
fn tile_shape_access() {
    let db = make_test_chipdb();
    assert!(db.node_ref(WireId::new(0, 0)).is_none());
    assert_eq!(db.tile_shape_timing_index(0), 0);
}

#[test]
fn speed_grade_accessible() {
    let db = make_test_chipdb();
    assert_eq!(db.num_speed_grades(), 1);
    let sg = db.speed_grade(0).unwrap();
    assert_eq!(sg.pip_classes.len(), 1);
    assert_eq!(sg.node_classes.len(), 1);
    assert_eq!(sg.cell_types.len(), 1);
}

#[test]
fn pip_timing_class_accessible() {
    use himbaechel_chipdb::read_packed;
    let db = make_test_chipdb();
    let sg = db.speed_grade(0).unwrap();
    let pip = PipId::new(0, 0);
    let tmg = db.pip_timing(sg, pip).unwrap();
    let fast_min: i32 = unsafe { read_packed!(tmg.int_delay, fast_min) };
    let slow_min: i32 = unsafe { read_packed!(tmg.int_delay, slow_min) };
    assert_eq!(fast_min, 100);
    assert_eq!(slow_min, 150);
}

#[test]
fn node_timing_class_accessible() {
    use himbaechel_chipdb::read_packed;
    let db = make_test_chipdb();
    let sg = db.speed_grade(0).unwrap();
    let wire = WireId::new(0, 0);
    let tmg = db.node_timing(sg, wire).unwrap();
    let fast_min: i32 = unsafe { read_packed!(tmg.delay, fast_min) };
    let slow_min: i32 = unsafe { read_packed!(tmg.delay, slow_min) };
    assert_eq!(fast_min, 50);
    assert_eq!(slow_min, 75);
}

#[test]
fn cell_timing_has_lut6_comb_arc() {
    use himbaechel_chipdb::read_packed;
    let db = make_test_chipdb();
    let sg = db.speed_grade(0).unwrap();
    let ct_idx = db.cell_timing_index(sg, 2).unwrap(); // ID_LUT6 = 2
    let ct = &sg.cell_types.get()[ct_idx];
    assert_eq!(ct.pins.len(), 1);
    let pin_tmg = &ct.pins.get()[0];
    assert_eq!(pin_tmg.comb_arcs.len(), 1);
    let arc = &pin_tmg.comb_arcs.get()[0];
    let fast_min: i32 = unsafe { read_packed!(arc.delay, fast_min) };
    let slow_min: i32 = unsafe { read_packed!(arc.delay, slow_min) };
    assert_eq!(fast_min, 200);
    assert_eq!(slow_min, 300);
}

use std::marker::PhantomData;

#[test]
fn relptr_size() {
    assert_eq!(mem::size_of::<RelPtr<u8>>(), 4);
    assert_eq!(mem::size_of::<RelPtr<u32>>(), 4);
}

#[test]
fn relslice_size() {
    assert_eq!(mem::size_of::<RelSlice<u8>>(), 8);
    assert_eq!(mem::size_of::<RelSlice<u32>>(), 8);
}

#[test]
fn relptr_resolve() {
    #[repr(C, packed)]
    struct TestData {
        ptr: RelPtr<u32>,
        value: u32,
    }
    let data = TestData {
        ptr: RelPtr {
            offset: 4, // points to the next field
            _phantom: PhantomData,
        },
        value: 0xDEADBEEF,
    };
    let resolved = data.ptr.get();
    let val = unsafe { std::ptr::read_unaligned(resolved) };
    assert_eq!(val, 0xDEADBEEF);
}

#[test]
fn relptr_self_reference() {
    let ptr: RelPtr<i32> = RelPtr {
        offset: 0,
        _phantom: PhantomData,
    };
    let resolved = ptr.get();
    assert_eq!(resolved as usize, std::ptr::addr_of!(ptr.offset) as usize);
}

#[test]
fn relptr_negative_offset() {
    #[repr(C, packed)]
    struct TestData {
        value: u32,
        ptr: RelPtr<u32>,
    }
    let data = TestData {
        value: 42,
        ptr: RelPtr {
            offset: -4, // points back to the previous field
            _phantom: PhantomData,
        },
    };
    let resolved = data.ptr.get();
    let val = unsafe { std::ptr::read_unaligned(resolved) };
    assert_eq!(val, 42);
}

#[test]
fn relslice_resolve() {
    // Layout: [offset: i32, length: u32, data: [u32; 3]]
    #[repr(C, packed)]
    struct TestData {
        slice: RelSlice<u32>,
        values: [u32; 3],
    }
    let data = TestData {
        slice: RelSlice {
            offset: 8, // skip past offset(4) + length(4)
            length: 3,
            _phantom: PhantomData,
        },
        values: [10, 20, 30],
    };
    let resolved = data.slice.get();
    assert_eq!(resolved.len(), 3);
    assert_eq!(resolved[0], 10);
    assert_eq!(resolved[1], 20);
    assert_eq!(resolved[2], 30);
}

#[test]
fn relslice_empty() {
    let slice: RelSlice<u32> = RelSlice {
        offset: 0,
        length: 0,
        _phantom: PhantomData,
    };
    assert!(slice.is_empty());
    assert_eq!(slice.len(), 0);
    assert_eq!(slice.get().len(), 0);
}

#[test]
fn relptr_is_null() {
    let null_ptr: RelPtr<u8> = RelPtr {
        offset: 0,
        _phantom: PhantomData,
    };
    assert!(null_ptr.is_null());

    let non_null_ptr: RelPtr<u8> = RelPtr {
        offset: 42,
        _phantom: PhantomData,
    };
    assert!(!non_null_ptr.is_null());
}

#[test]
fn relptr_debug() {
    let ptr: RelPtr<u8> = RelPtr {
        offset: 123,
        _phantom: PhantomData,
    };
    let debug = format!("{:?}", ptr);
    assert_eq!(debug, "RelPtr(offset=123)");
}

#[test]
fn relslice_debug() {
    let slice: RelSlice<u8> = RelSlice {
        offset: 10,
        length: 5,
        _phantom: PhantomData,
    };
    let debug = format!("{:?}", slice);
    assert_eq!(debug, "RelSlice(offset=10, length=5)");
}

fn chipdb_with_known_id_count(count: i32) -> Vec<u8> {
    let mut bytes = SyntheticChipDbBuilder::build_minimal(PipRc::default());
    let field =
        4 + mem::size_of::<ChipInfoPod>() + mem::offset_of!(ChipInfoTailPod, extra_constids);
    let offset = i32::from_le_bytes(bytes[field..field + 4].try_into().unwrap());
    let known_id_count = (field as i32 + offset) as usize;
    bytes[known_id_count..known_id_count + 4].copy_from_slice(&count.to_le_bytes());
    bytes
}

fn write_chipdb(bytes: &[u8]) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), bytes).unwrap();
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
