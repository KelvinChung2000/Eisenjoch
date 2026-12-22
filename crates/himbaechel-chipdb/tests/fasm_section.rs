use himbaechel_chipdb::chipdb::fabric::{Fabric, FabricPip, FabricTileType};
use himbaechel_chipdb::chipdb::*;
use himbaechel_chipdb::fasm_section::*;
use rstest::rstest;

fn texts(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

fn chip_data() -> Vec<u8> {
    fabric().to_bytes(FormatVersion::V6)
}

fn fabric() -> Fabric {
    let pip = |source, destination| FabricPip {
        source,
        destination,
    };
    Fabric {
        known_ids: texts(&["CLK", "RST"]),
        tile_types: vec![
            FabricTileType {
                name: "SWITCH".to_owned(),
                wires: texts(&["IN", "CLK", "OUT"]),
                pips: vec![pip(0, 1), pip(1, 2), pip(0, 2)],
                bels: vec![],
            },
            FabricTileType {
                name: "LOGIC".to_owned(),
                wires: texts(&["A", "F"]),
                pips: vec![pip(0, 1)],
                bels: vec![],
            },
        ],
        grid: vec![vec![0, 1], vec![1, 0]],
        nodes: vec![],
    }
}

fn pip(kind: PipKind, feature: Option<u32>) -> Pip {
    Pip {
        kind,
        elsewhere: false,
        through: None,
        feature,
        needs: vec![],
    }
}

fn feature(name: &str, bits: &[Bit]) -> Feature {
    Feature {
        name: name.to_owned(),
        width: 2,
        bits: bits.to_vec(),
    }
}

fn switch(prefix: &str) -> TileType {
    TileType {
        chip_type: 0,
        pips: vec![
            Some(Pip {
                needs: vec![1, 2],
                elsewhere: true,
                ..pip(PipKind::Programmable, Some(0))
            }),
            None,
            Some(pip(PipKind::Default, None)),
        ],
        sites: vec![],
        features: vec![
            feature(
                &format!("{prefix}.IN"),
                &[
                    Bit {
                        address: 0,
                        number: 7,
                        value: true,
                    },
                    Bit {
                        address: 1,
                        number: 8,
                        value: false,
                    },
                ],
            ),
            feature("ENABLE", &[]),
            feature("DRIVE", &[]),
        ],
    }
}

fn logic() -> TileType {
    TileType {
        chip_type: 1,
        pips: vec![Some(Pip {
            through: Some(0),
            ..pip(PipKind::Undocumented, None)
        })],
        sites: vec![
            Site {
                site_type: "SLICE".to_owned(),
                prefix: Some("A".to_owned()),
                pins: vec![
                    Pin {
                        name: "A1".to_owned(),
                        wire: 0,
                        direction: PinDirection::Input,
                        constant: None,
                    },
                    Pin {
                        name: "O".to_owned(),
                        wire: 1,
                        direction: PinDirection::Output,
                        constant: Some(Constant::Vcc),
                    },
                ],
            },
            Site {
                site_type: "TIE\u{2013}OFF".to_owned(),
                prefix: None,
                pins: vec![],
            },
        ],
        features: vec![],
    }
}

fn tile(name: &str, tile_type: u32, sites: &[&str]) -> Tile {
    Tile {
        name: name.to_owned(),
        tile_type,
        sites: texts(sites),
    }
}

fn section() -> FasmSection {
    FasmSection {
        known_ids: texts(&["CLK", "RST"]),
        parts: texts(&["part-1", "part-2"]),
        tiles: vec![
            tile("X0Y0", 0, &[]),
            tile("X1Y0", 2, &["X1Y0.A", "TIE_0"]),
            tile("X0Y1", 2, &["X0Y1.A", "TIE_1"]),
            tile("X1Y1", 1, &[]),
        ],
        tile_types: vec![switch("LEFT"), switch("RIGHT"), logic()],
    }
}

fn file() -> Vec<u8> {
    with_fasm_section(&chip_data(), &section()).expect("the section fits the chip data")
}

#[test]
fn a_section_reads_back_as_it_was_written() {
    let bytes = file();
    let on_disk = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(on_disk.path(), &bytes).unwrap();
    for db in [ChipDb::from_bytes(&bytes), ChipDb::load(on_disk.path())] {
        assert_eq!(db.expect("loads").fasm(), Some(&section()));
    }
}

#[test]
fn a_file_without_a_section_has_no_fasm_names() {
    let known = section().known_ids;
    let db = ChipDb::from_bytes_with_known_constids(&chip_data(), &known).expect("loads");
    assert_eq!(db.fasm(), None);
}

#[rstest]
fn a_second_write_replaces_the_section(#[values(0, 1, 4, 7)] tail: usize) {
    let chip_data = [chip_data(), vec![0xa5; tail]].concat();
    let other = FasmSection {
        parts: texts(&["another-part"]),
        ..section()
    };
    let first = with_fasm_section(&chip_data, &section()).unwrap();
    let second = with_fasm_section(&first, &other).unwrap();

    assert!(first.starts_with(&chip_data));
    assert_eq!(first, with_fasm_section(&first, &section()).unwrap());
    assert_eq!(second, with_fasm_section(&chip_data, &other).unwrap());
    assert_eq!(first, with_fasm_section(&second, &section()).unwrap());
}

#[test]
fn a_section_supplies_the_known_constids() {
    assert!(matches!(
        ChipDb::from_bytes(&chip_data()),
        Err(ChipDbError::KnownConstidMismatch {
            has_fasm_section: false,
            ..
        })
    ));
    let db = ChipDb::from_bytes(&file()).expect("loads");
    let names: Vec<_> = (0..4).map(|id| db.constid_str(id)).collect();
    assert_eq!(names, [Some(""), Some("CLK"), Some("RST"), Some("SWITCH")]);
}

#[rstest]
#[case::equal(&["CLK", "RST"], None)]
#[case::other_order(&["RST", "CLK"], Some(1))]
#[case::other_name(&["CLK", "SET"], Some(2))]
#[case::shorter(&["CLK"], Some(2))]
#[case::empty(&[], Some(1))]
fn supplied_constids_must_equal_those_of_the_section(
    #[case] supplied: &[&str],
    #[case] conflict: Option<usize>,
) {
    let found = match ChipDb::from_bytes_with_known_constids(&file(), &texts(supplied)) {
        Ok(_) => None,
        Err(ChipDbError::KnownConstidConflict { id }) => Some(id),
        Err(other) => panic!("unexpected error: {other}"),
    };
    assert_eq!(found, conflict);
}

#[rstest]
#[case::none(&[])]
#[case::one_too_many(&["CLK", "RST", "SET"])]
fn a_section_with_a_wrong_number_of_known_constids_is_rejected(#[case] known_ids: &[&str]) {
    let section = FasmSection {
        known_ids: texts(known_ids),
        ..section()
    };
    assert!(matches!(
        with_fasm_section(&chip_data(), &section),
        Err(ChipDbError::KnownConstidMismatch {
            db_count: 3,
            has_fasm_section: true,
            ..
        })
    ));
}

#[rstest]
#[case::two_wires_with_one_name(
    |f: &mut Fabric| f.tile_types[0].wires[2] = "IN".to_owned(),
    FasmSectionError::DuplicateWire { tile_type: "SWITCH".to_owned(), wire: "IN".to_owned() }
)]
#[case::parallel_pips(
    |f: &mut Fabric| f.tile_types[0].pips[2].destination = 1,
    FasmSectionError::ParallelPips {
        tile_type: "SWITCH".to_owned(),
        from: "IN".to_owned(),
        to: "CLK".to_owned(),
    }
)]
fn chip_data_that_fasm_cannot_name_is_rejected(
    #[case] change: fn(&mut Fabric),
    #[case] expected: FasmSectionError,
) {
    let mut fabric = fabric();
    change(&mut fabric);
    match with_fasm_section(&fabric.to_bytes(FormatVersion::V6), &section()) {
        Err(ChipDbError::FasmSection(error)) => assert_eq!(error, expected),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[rstest]
#[case::no_part(|s: &mut FasmSection| s.parts.clear(), FasmSectionError::NoParts)]
#[case::tile_count(
    |s: &mut FasmSection| { s.tiles.pop(); },
    FasmSectionError::TileCount { section: 3, chip: 4 }
)]
#[case::chip_type(
    |s: &mut FasmSection| s.tiles[3] = tile("X1Y1", 2, &["X1Y1.A", "TIE_2"]),
    FasmSectionError::ChipType {
        tile: "X1Y1".to_owned(),
        section: "LOGIC".to_owned(),
        chip: "SWITCH".to_owned(),
    }
)]
#[case::pip_count(
    |s: &mut FasmSection| s.tile_types[2].pips.push(None),
    FasmSectionError::PipCount { tile_type: "LOGIC".to_owned(), section: 2, chip: 1 }
)]
#[case::through_a_site_without_a_pin(
    |s: &mut FasmSection| s.tile_types[2].pips[0].as_mut().unwrap().through = Some(1),
    FasmSectionError::ThroughWithoutPin {
        tile_type: "LOGIC".to_owned(),
        from: "A".to_owned(),
        to: "F".to_owned(),
        wire: "A".to_owned(),
    }
)]
#[case::site_count(
    |s: &mut FasmSection| { s.tiles[1].sites.pop(); },
    FasmSectionError::SiteCount { tile: "X1Y0".to_owned(), names: 1, sites: 2 }
)]
#[case::duplicate_tile(
    |s: &mut FasmSection| s.tiles[3].name = "X0Y0".to_owned(),
    FasmSectionError::DuplicateTile { name: "X0Y0".to_owned() }
)]
#[case::duplicate_site_in_one_tile(
    |s: &mut FasmSection| s.tiles[1].sites[1] = "X1Y0.A".to_owned(),
    FasmSectionError::DuplicateSite { name: "X1Y0.A".to_owned() }
)]
#[case::duplicate_site_in_two_tiles(
    |s: &mut FasmSection| s.tiles[2].sites[1] = "TIE_0".to_owned(),
    FasmSectionError::DuplicateSite { name: "TIE_0".to_owned() }
)]
#[case::duplicate_feature(
    |s: &mut FasmSection| s.tile_types[0].features[2].name = "ENABLE".to_owned(),
    FasmSectionError::DuplicateFeature {
        tile_type: "SWITCH".to_owned(),
        feature: "ENABLE".to_owned(),
    }
)]
#[case::shared_feature(
    |s: &mut FasmSection| s.tile_types[1].pips[2] = Some(pip(PipKind::Always, Some(0))),
    FasmSectionError::SharedFeature {
        tile_type: "SWITCH".to_owned(),
        feature: "RIGHT.IN".to_owned(),
    }
)]
#[case::bit_address(
    |s: &mut FasmSection| s.tile_types[0].features[0].width = 1,
    FasmSectionError::BitAddress {
        tile_type: "SWITCH".to_owned(),
        feature: "LEFT.IN".to_owned(),
        address: 1,
        width: 1,
    }
)]
#[case::reserved_feature_index(
    |s: &mut FasmSection| s.tile_types[0].pips[2] = Some(pip(PipKind::Always, Some(u32::MAX))),
    FasmSectionError::ReservedIndex
)]
fn a_section_that_breaks_a_rule_is_not_written(
    #[case] change: fn(&mut FasmSection),
    #[case] expected: FasmSectionError,
) {
    let mut section = section();
    change(&mut section);
    match with_fasm_section(&chip_data(), &section) {
        Err(ChipDbError::FasmSection(error)) => assert_eq!(error, expected),
        other => panic!("unexpected result: {other:?}"),
    }
}

fn malformed(result: Result<ChipDb, ChipDbError>) -> (String, Fault) {
    match result {
        Err(ChipDbError::Malformed { field, fault, .. }) => (field.to_string(), fault),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[rstest]
#[case::tile_type(|s: &mut FasmSection| s.tiles[0].tile_type = 3, "tiles[0].tile_type", 3, 3)]
#[case::chip_type(|s: &mut FasmSection| s.tile_types[1].chip_type = 2, "tile_types[1].chip_type", 2, 2)]
#[case::through(
    |s: &mut FasmSection| s.tile_types[2].pips[0].as_mut().unwrap().through = Some(2),
    "tile_types[2].pips[0].through", 2, 2
)]
#[case::feature(
    |s: &mut FasmSection| s.tile_types[0].pips[0].as_mut().unwrap().feature = Some(3),
    "tile_types[0].pips[0].feature", 3, 3
)]
#[case::needs(
    |s: &mut FasmSection| s.tile_types[0].pips[0].as_mut().unwrap().needs[1] = u32::MAX,
    "tile_types[0].pips[0].needs[1]", u32::MAX.into(), 3
)]
#[case::wire(
    |s: &mut FasmSection| s.tile_types[2].sites[0].pins[1].wire = 2,
    "tile_types[2].sites[0].pins[1].wire", 2, 2
)]
fn an_index_out_of_range_is_not_written(
    #[case] change: fn(&mut FasmSection),
    #[case] field: &str,
    #[case] index: i64,
    #[case] len: usize,
) {
    let mut section = section();
    change(&mut section);
    let result = with_fasm_section(&chip_data(), &section).map(|_| unreachable!());
    assert_eq!(
        malformed(result),
        (
            format!("fasm_section.{field}"),
            Fault::IndexOutOfRange { index, len }
        )
    );
}

const TRAILER: usize = 16;
const STRINGS: usize = 4;
const TILES: usize = 28;
const TILE_TYPES: usize = 36;
const TILE_TYPE_SIZE: usize = 28;

fn section_start(file: &[u8]) -> usize {
    let end = file.len() - TRAILER;
    let length = u64::from_le_bytes(file[end..end + 8].try_into().unwrap());
    end - length as usize
}

fn read_i32(file: &[u8], at: usize) -> i32 {
    i32::from_le_bytes(file[at..at + 4].try_into().unwrap())
}

fn follow(file: &[u8], field: usize) -> usize {
    (field as i64 + i64::from(read_i32(file, field))) as usize
}

fn tile_type_list(file: &[u8], tile_type: usize, list: usize) -> usize {
    let types = follow(file, section_start(file) + TILE_TYPES);
    follow(file, types + tile_type * TILE_TYPE_SIZE + list)
}

#[rstest]
#[case::kind(
    |f: &[u8]| tile_type_list(f, 0, 4),
    6,
    "tile_types[0].pips[0].kind", Fault::IndexOutOfRange { index: 6, len: 6 }
)]
#[case::elsewhere(
    |f: &[u8]| tile_type_list(f, 0, 4) + 2,
    2,
    "tile_types[0].pips[0].elsewhere", Fault::IndexOutOfRange { index: 2, len: 2 }
)]
#[case::internal_pip_with_a_feature(
    |f: &[u8]| tile_type_list(f, 0, 4),
    0,
    "tile_types[0].pips[0]", Fault::NamedInternalPip
)]
#[case::direction(
    |f: &[u8]| follow(f, tile_type_list(f, 2, 12) + 8) + 8,
    2,
    "tile_types[2].sites[0].pins[0].direction", Fault::IndexOutOfRange { index: 2, len: 2 }
)]
#[case::constant(
    |f: &[u8]| follow(f, tile_type_list(f, 2, 12) + 8) + 10,
    3,
    "tile_types[2].sites[0].pins[0].constant", Fault::IndexOutOfRange { index: 3, len: 3 }
)]
#[case::bit_value(
    |f: &[u8]| follow(f, tile_type_list(f, 0, 20) + 8) + 8,
    2,
    "tile_types[0].features[0].bits[0].value", Fault::IndexOutOfRange { index: 2, len: 2 }
)]
#[case::text_that_is_not_utf8(
    |f: &[u8]| follow(f, follow(f, section_start(f) + STRINGS)),
    0xff,
    "strings[0]", Fault::NotUtf8
)]
#[case::misaligned_list(
    |f: &[u8]| section_start(f) + 12,
    1,
    "known_ids", Fault::Misaligned { align: 4 }
)]
fn a_corrupt_record_is_rejected(
    #[case] position: fn(&[u8]) -> usize,
    #[case] byte: u8,
    #[case] field: &str,
    #[case] fault: Fault,
) {
    let mut file = file();
    let position = position(&file);
    file[position] = byte;
    assert_eq!(
        malformed(ChipDb::from_bytes(&file)),
        (format!("fasm_section.{field}"), fault)
    );
}

#[test]
fn a_list_that_leaves_the_file_is_rejected() {
    let mut file = file();
    let field = section_start(&file) + TILES;
    file[field..field + 4].copy_from_slice(&i32::MAX.to_le_bytes());
    let (path, fault) = malformed(ChipDb::from_bytes(&file));
    assert_eq!(path, "fasm_section.tiles");
    assert!(matches!(fault, Fault::OutOfBounds { .. }));
}

#[rstest]
#[case::another_version(
    |f: &[u8]| section_start(f),
    3,
    FasmSectionError::Version { found: 2, supported: 1 }
)]
#[case::length_beyond_the_file(
    |f: &[u8]| f.len() - 9,
    0xff,
    FasmSectionError::Trailer
)]
#[case::misaligned_start(
    |f: &[u8]| f.len() - 16,
    1,
    FasmSectionError::Trailer
)]
fn an_unreadable_section_is_rejected(
    #[case] position: fn(&[u8]) -> usize,
    #[case] flipped: u8,
    #[case] expected: FasmSectionError,
) {
    let mut file = file();
    let position = position(&file);
    file[position] ^= flipped;
    match ChipDb::from_bytes(&file) {
        Err(ChipDbError::FasmSection(error)) => assert_eq!(error, expected),
        other => panic!("unexpected result: {other:?}"),
    }
}

#[test]
fn a_trailer_without_a_length_is_rejected() {
    assert!(matches!(
        ChipDb::from_bytes(b"FASMSECT"),
        Err(ChipDbError::FasmSection(FasmSectionError::Trailer))
    ));
}

#[test]
fn a_file_cut_short_does_not_load() {
    let file = file();
    for length in 0..file.len() {
        assert!(
            ChipDb::from_bytes(&file[..length]).is_err(),
            "loads with {length} of {} bytes",
            file.len()
        );
    }
}

#[test]
fn a_section_cut_short_does_not_load() {
    let file = file();
    let start = section_start(&file);
    let (body, trailer) = file.split_at(file.len() - TRAILER);
    for end in start..body.len() {
        let length = ((end - start) as u64).to_le_bytes();
        let cut = [&body[..end], &length, &trailer[8..]].concat();
        assert!(
            ChipDb::from_bytes(&cut).is_err(),
            "loads with {} of {} section bytes",
            end - start,
            body.len() - start
        );
    }
}

#[rstest]
fn a_changed_byte_never_panics(#[values(0x01, 0x80, 0xff)] mask: u8) {
    let mut file = file();
    for position in 0..file.len() {
        file[position] ^= mask;
        if let Ok(db) = ChipDb::from_bytes(&file) {
            assert!(db.fasm().is_none_or(|s| s.tiles.len() == 4));
        }
        file[position] ^= mask;
    }
}
