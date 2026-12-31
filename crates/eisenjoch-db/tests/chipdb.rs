use std::mem::offset_of;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eisenjoch_db::chipdb::{ChipDb, FormatVersion, PipDataPod, TileTypePod};
use himbaechel_chipdb::chipdb::fabric::{Fabric, FabricPip, FabricTileType};
use himbaechel_chipdb::chipdb::{self as reader, ChipInfoPod};
use himbaechel_chipdb::device_section::{with_device_section, DeviceSection};
use himbaechel_device::Device;
use himbaechel_fixtures::source_first;
use rstest::rstest;

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../eisenjoch/tests/fixtures")
        .join(name)
}

#[test]
fn xilinx_constids_match_upstream() {
    let read = |path: &str| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
        std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    };
    let upstream = "../../third_party/nextpnr/himbaechel/uarch/xilinx/constids.inc";
    let copy = "src/chipdb/xilinx_constids.inc";
    assert!(
        read(upstream) == read(copy),
        "nextpnr changed its xilinx constids. Copy third_party/nextpnr/himbaechel/uarch/xilinx/constids.inc \
         to crates/eisenjoch-db/src/chipdb/xilinx_constids.inc."
    );
}

fn read_i32(bytes: &[u8], at: usize) -> i32 {
    let word = bytes[at..].first_chunk().expect("the file holds a word");
    i32::from_le_bytes(*word)
}

fn target(bytes: &[u8], pointer: usize) -> usize {
    pointer
        .checked_add_signed(read_i32(bytes, pointer) as isize)
        .expect("a relative pointer stays in the file")
}

#[rstest]
#[case::lc("X1Y1", "A", "FABULOUS_LC")]
#[case::io("X0Y1", "B", "IO_1_bidirectional_frame_config_pass")]
#[case::compiled_in_type("X0Y0", "GND_DRV", "GND_DRV")]
fn fabulous_chipdb_resolves_compiled_in_constids(
    #[case] tile: &str,
    #[case] bel: &str,
    #[case] bel_type: &str,
) {
    let path = fixture("fabulous.bin");
    let bytes = std::fs::read(&path).expect("FABulous fixture");
    for db in [ChipDb::load(&path), ChipDb::from_bytes(&bytes)] {
        let db = db.expect("FABulous chipdb loads with its compiled-in constids");
        let found = db
            .bels()
            .find(|&b| db.tile_name(b.tile()) == tile && db.bel_name(b) == bel)
            .unwrap_or_else(|| panic!("{tile}/{bel} exists"));
        assert_eq!(db.bel_type(found), bel_type);
    }
}

/// The file of a `uarch` fabric with one PIP, which has these `flags`.
fn file(uarch: &str, flags: u32) -> Vec<u8> {
    let fabric = Fabric {
        tile_types: vec![FabricTileType {
            name: "TILE".to_owned(),
            wires: vec!["A".to_owned(), "B".to_owned()],
            pips: vec![FabricPip {
                source: 0,
                destination: 1,
            }],
            bels: vec![],
        }],
        grid: vec![vec![0]],
        ..Fabric::default()
    };
    let mut bytes = fabric.to_bytes_of(FormatVersion::V9, uarch);
    let tile_type = target(
        &bytes,
        target(&bytes, 0) + offset_of!(ChipInfoPod, tile_types),
    );
    let pip = target(&bytes, tile_type + offset_of!(TileTypePod, pips));
    let at = pip + offset_of!(PipDataPod, flags);
    bytes[at..at + 4].copy_from_slice(&flags.to_le_bytes());
    bytes
}

#[rstest]
#[case::plain_pips("xilinx", 0, false, None)]
#[case::flagged_pips("xilinx", 3, false, Some("xilinx_device_section"))]
#[case::flagged_pips_and_a_device_section("xilinx", 3, true, None)]
#[case::fabulous("FABulous", 0, false, Some("fabulous_device_section"))]
#[case::fabulous_and_a_device_section("FABulous", 0, true, None)]
#[case::flags_of_another_architecture("example", 3, false, None)]
fn a_database_with_facts_of_its_architecture_needs_a_device_section(
    #[case] uarch: &str,
    #[case] flags: u32,
    #[case] has_section: bool,
    #[case] missing: Option<&str>,
) {
    let mut db = reader::ChipDb::from_bytes(&file(uarch, flags)).expect("the reader takes it");
    if has_section {
        let bytes = with_device_section(&db, &DeviceSection::default()).expect("the section fits");
        db = reader::ChipDb::from_bytes(&bytes).expect("the reader takes it");
    }
    let refused = ChipDb::try_from(db).err().map(|error| error.to_string());
    let condition =
        "has no device section, which declares what its wires do not show. Add one with";
    let expected =
        missing.map(|producer| format!("{condition} `uv run python -m chip_database.{producer} "));
    match expected {
        None => assert_eq!(refused, None),
        Some(text) => assert!(
            refused.as_ref().is_some_and(|error| error.contains(&text)),
            "{refused:?}"
        ),
    }
}

#[test]
fn chipdb_shares_the_database_of_a_device() {
    let device = Device::from_bytes(&source_first::file(FormatVersion::V6)).expect("a device");
    let db = ChipDb::try_from(Arc::clone(device.chipdb())).expect("Eisenjoch reads the device");
    assert!(std::ptr::eq::<himbaechel_chipdb::chipdb::ChipDb>(
        &raw const *db,
        &raw const **device.chipdb()
    ));
}
