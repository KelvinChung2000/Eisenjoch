use std::mem::offset_of;

use himbaechel_chipdb::chipdb::testutil::{PipRc, SyntheticChipDbBuilder};
use himbaechel_chipdb::chipdb::*;
use rstest::rstest;
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

#[derive(
    Debug, Clone, Copy, PartialEq, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned,
)]
#[repr(C, packed)]
struct RulePod {
    driver: i32,
    user: i32,
}

#[derive(FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
struct ChipExtraPod {
    contexts: i32,
    rules: RelSlice<RulePod>,
}

const RULES: [RulePod; 2] = [
    RulePod { driver: 1, user: 2 },
    RulePod { driver: 3, user: 4 },
];
const FIELD: usize = 4 + size_of::<ChipInfoPod>() + offset_of!(ChipInfoTailPod, extra_data);

fn chipdb_with_extra_data(offset: i32, rules: u32) -> ChipDb {
    let mut bytes = SyntheticChipDbBuilder::build_minimal(PipRc::default());
    let extra = bytes.len();
    let after_list = size_of::<ChipExtraPod>() - offset_of!(ChipExtraPod, rules);
    let list = RelSlice {
        offset: after_list as i32,
        length: rules,
        ..RelSlice::EMPTY
    };
    bytes.extend(
        ChipExtraPod {
            contexts: 2,
            rules: list,
        }
        .as_bytes(),
    );
    bytes.extend(RULES.as_bytes());
    let pointer = (extra - FIELD) as i32 + offset;
    bytes[FIELD..FIELD + 4].copy_from_slice(&pointer.to_le_bytes());
    ChipDb::from_bytes(&bytes).expect("the uarch data does not matter for loading")
}

fn read(db: &ChipDb) -> Result<Vec<RulePod>, ChipDbError> {
    let pointer = &db.chip_info_tail().extra_data;
    let extra: &ChipExtraPod = db
        .extra_data("chip_extra", pointer)?
        .expect("the pointer is not null");
    Ok(db.extra_list("rules", &extra.rules)?.to_vec())
}

#[test]
fn extra_data_reads_as_the_type_of_its_uarch() {
    assert_eq!(read(&chipdb_with_extra_data(0, 2)).unwrap(), RULES);
}

#[test]
fn a_null_pointer_is_no_extra_data() {
    let bytes = SyntheticChipDbBuilder::build_minimal(PipRc::default());
    let db = ChipDb::from_bytes(&bytes).unwrap();
    let extra = db.extra_data::<ChipExtraPod>("chip_extra", &db.chip_info_tail().extra_data);
    assert!(extra.unwrap().is_none());
}

#[rstest]
#[case::record_past_the_end(20, 2, "chip_extra")]
#[case::list_past_the_end(0, 3, "rules")]
fn extra_data_outside_the_file_is_malformed(
    #[case] offset: i32,
    #[case] rules: u32,
    #[case] name: &str,
) {
    let error = read(&chipdb_with_extra_data(offset, rules)).unwrap_err();
    assert!(
        matches!(&error, ChipDbError::Malformed { field, fault: Fault::OutOfBounds { .. }, .. } if field.to_string() == name),
        "{error}"
    );
}
