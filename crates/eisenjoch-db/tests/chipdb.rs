use std::mem::offset_of;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use eisenjoch_db::chipdb::{
    BelDataPod, BelExtraDataPod, ChipDb, ChipDbError, ChipExtraDataPod, FormatVersion, PipDataPod,
    RelSlice, TileTypePod,
};
use himbaechel_chipdb::chipdb::fabric::{Fabric, FabricPip, FabricTileType, XilinxFabric};
use himbaechel_chipdb::chipdb::{self as reader, ChipInfoPod, ChipInfoTailPod};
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

/// The position of the FABulous chip extra data of a version 6 file.
fn chip_extra(bytes: &[u8]) -> usize {
    let tail = target(bytes, 0) + size_of::<ChipInfoPod>();
    target(bytes, tail + offset_of!(ChipInfoTailPod, extra_data))
}

/// The position of the extra data of the first BEL with pin flags.
fn bel_extra(bytes: &[u8]) -> usize {
    let types = target(bytes, 0) + offset_of!(ChipInfoPod, tile_types);
    let list_start = |list: usize| target(bytes, list);
    let length = |list: usize| read_i32(bytes, list + offset_of!(RelSlice<u8>, length)) as usize;
    (0..length(types))
        .map(|index| list_start(types) + index * size_of::<TileTypePod>())
        .map(|tile_type| tile_type + offset_of!(TileTypePod, bels))
        .flat_map(|bels| (0..length(bels)).map(move |bel| (bels, bel)))
        .map(|(bels, bel)| list_start(bels) + bel * size_of::<BelDataPod>())
        .map(|bel| target(bytes, bel + offset_of!(BelDataPod, extra_data)))
        .find(|extra| length(extra + offset_of!(BelExtraDataPod, pin_flags)) > 0)
        .expect("a BEL has pin flags")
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

#[rstest]
#[case::packing_rules(
    "chip_extra.packing_rules",
    |b: &[u8]| chip_extra(b) + offset_of!(ChipExtraDataPod, packing_rules)
)]
#[case::pin_flags(
    "bel_extra.pin_flags",
    |b: &[u8]| bel_extra(b) + offset_of!(BelExtraDataPod, pin_flags)
)]
fn fabulous_records_outside_the_file_are_rejected(
    #[case] name: &str,
    #[case] list: fn(&[u8]) -> usize,
) {
    let mut bytes = std::fs::read(fixture("fabulous_cgra.bin")).expect("FABulous fixture");
    let length = list(&bytes) + offset_of!(RelSlice<u8>, length);
    bytes[length..length + 4].copy_from_slice(&i32::MAX.to_le_bytes());
    let error = ChipDb::from_bytes(&bytes).expect_err("a corrupt chipdb must not load");
    assert!(
        matches!(&error, ChipDbError::Malformed { field, .. } if field.to_string() == name),
        "{error}"
    );
}

/// The file of a `xilinx` fabric with one PIP, which has these `flags`.
fn xilinx_file(flags: u32) -> Vec<u8> {
    let xilinx = XilinxFabric {
        fabric: Fabric {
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
        },
        sites: vec![],
    };
    let mut bytes = xilinx.to_bytes(FormatVersion::V9);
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
#[case::plain_pips(0, false, true)]
#[case::flagged_pips(3, false, false)]
#[case::flagged_pips_and_a_device_section(3, true, true)]
fn a_xilinx_database_with_pip_flags_needs_a_device_section(
    #[case] flags: u32,
    #[case] has_section: bool,
    #[case] loads: bool,
) {
    let mut db = reader::ChipDb::from_bytes(&xilinx_file(flags)).expect("the reader takes it");
    if has_section {
        let bytes = with_device_section(&db, &DeviceSection::default()).expect("the section fits");
        db = reader::ChipDb::from_bytes(&bytes).expect("the reader takes it");
    }
    match ChipDb::try_from(db) {
        Ok(_) => assert!(loads),
        Err(error) => {
            assert!(!loads);
            assert!(
                error.to_string().contains(
                    "has no device section, which declares its sites and LUT slots. Add one with"
                ),
                "{error}"
            );
        }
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
