use std::path::Path;

use eisenjoch_db::chipdb::{
    compiled_constids, with_fabulous_device_section, BelDataPod, ChipDb, FabulousSectionError,
    PipDataPod,
};
use himbaechel_chipdb::chipdb::{self as reader, RawRecords};
use himbaechel_chipdb::device_section::{Contexts, DeviceSection, RegisterCell};
use rstest::rstest;

const FABULOUS: &str = "fabulous.bin";

fn fixture(name: &str) -> Vec<u8> {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../eisenjoch/tests/fixtures");
    std::fs::read(folder.join(name)).expect("the fixture is there")
}

fn read(chip_data: &[u8]) -> reader::ChipDb {
    reader::ChipDb::from_bytes_with_uarch_constids(chip_data, compiled_constids)
        .expect("the reader takes the fixture")
}

fn section(name: &str) -> DeviceSection {
    let chip_data = with_fabulous_device_section(&fixture(name)).expect("the section fits");
    let chipdb = ChipDb::from_bytes(&chip_data).expect("Eisenjoch takes it");
    chipdb.device().expect("it has a section").clone()
}

fn overwrite<T>(chip: &reader::ChipDb, field: *const T, value: &[u8]) -> Vec<u8> {
    let mut chip_data = chip.bytes().to_vec();
    let at = field.addr() - chip.bytes().as_ptr().addr();
    chip_data[at..][..value.len()].copy_from_slice(value);
    chip_data
}

fn first_pip(chip: &reader::ChipDb) -> &PipDataPod {
    let mut tile_types = chip.chip_info().tile_types.get().iter();
    tile_types
        .find_map(|tile_type| tile_type.pips.get().first())
        .expect("the fabric has a PIP")
}

fn first_bel(chip: &reader::ChipDb) -> &BelDataPod {
    let mut tile_types = chip.chip_info().tile_types.get().iter();
    tile_types
        .find_map(|tile_type| tile_type.bels.get().first())
        .expect("the fabric has a BEL")
}

fn with_pip_flags(flags: u32) -> Vec<u8> {
    let chip = read(&fixture(FABULOUS));
    let field = &raw const first_pip(&chip).flags;
    overwrite(&chip, field, &flags.to_le_bytes())
}

fn with_bel_z(z: i16) -> Vec<u8> {
    let chip = read(&fixture(FABULOUS));
    let field = &raw const first_bel(&chip).z;
    overwrite(&chip, field, &z.to_le_bytes())
}

#[rstest]
#[case::with_logic_cells(FABULOUS, &["FABULOUS_LC"], None)]
#[case::with_contexts("fabulous_cgra.bin", &[], Some(2))]
fn a_fabric_declares_its_logic_cell_and_contexts(
    #[case] name: &str,
    #[case] logic_cells: &[&str],
    #[case] contexts: Option<u32>,
) {
    let section = section(name);
    let declared: Vec<_> = section
        .logic_cells
        .iter()
        .map(|cell| &cell.bel_type)
        .collect();
    assert_eq!(declared, logic_cells);
    assert_eq!(
        section.contexts,
        contexts.map(|count| Contexts {
            count,
            crossing_wire_type: "NEXT_CYCLE".into(),
        })
    );
    assert!(section.sparse_switches);
}

#[rstest]
#[case::plain("LUTFF", &[], &[("EN", true), ("SR", false)], false)]
#[case::enable("LUTFF_E", &[("E", "EN")], &[("SR", false)], false)]
#[case::reset("LUTFF_SR", &[("R", "SR")], &[("EN", true)], false)]
#[case::enable_and_set("LUTFF_ESS", &[("E", "EN"), ("S", "SR")], &[], true)]
fn the_letters_of_a_register_name_its_pins(
    #[case] cell_type: &str,
    #[case] control_ports: &[(&str, &str)],
    #[case] ties: &[(&str, bool)],
    #[case] is_set: bool,
) {
    let [logic_cell] = &section(FABULOUS).logic_cells[..] else {
        panic!("the fabric has one logic cell");
    };
    let mut registers = logic_cell.registers.iter();
    let register = registers.find(|cell| cell.cell_type == cell_type);
    let ports = [("CLK", "CLK"), ("O", "O")].iter().chain(control_ports);
    assert_eq!(
        register,
        Some(&RegisterCell {
            cell_type: cell_type.into(),
            data: "D".into(),
            ports: ports
                .map(|&(port, pin)| (port.into(), pin.into()))
                .collect(),
            ties: ties.iter().map(|&(pin, high)| (pin.into(), high)).collect(),
            settings: is_set
                .then(|| ("SET_NORESET".into(), true))
                .into_iter()
                .collect(),
        })
    );
}

#[rstest]
#[case::start(1, &[])]
#[case::end(3, &[0])]
fn a_tile_type_has_chains_when_a_pip_ends_one(#[case] flags: u32, #[case] ends: &[u32]) {
    let chip_data = with_fabulous_device_section(&with_pip_flags(flags)).expect("the section fits");
    let chip = read(&chip_data);
    let tile_types = &chip.device().expect("it has a section").tile_types;
    let chained: Vec<_> = tile_types
        .iter()
        .map(|tile| &tile.chains.ends[..])
        .collect();
    assert_eq!(chained.concat(), ends);
}

#[rstest]
#[case::another_architecture(fixture("example.bin"), "Give one of the architecture FABulous.")]
#[case::unknown_place_in_a_chain(with_pip_flags(4), "has flags 4, and the flags are 0 to 3.")]
#[case::z_of_another_context(with_bel_z(999), "is in context 0, and its z 999 belongs to context")]
fn a_database_that_the_exporter_did_not_write_is_refused(
    #[case] chip_data: Vec<u8>,
    #[case] reason: &str,
) {
    let error: FabulousSectionError = with_fabulous_device_section(&chip_data).unwrap_err();
    assert!(error.to_string().contains(reason), "{error}");
}

#[test]
fn a_section_replaces_the_one_that_is_there() {
    let once = with_fabulous_device_section(&fixture(FABULOUS)).expect("the section fits");
    let twice = with_fabulous_device_section(&once).expect("the section fits");
    assert!(once == twice);
}
