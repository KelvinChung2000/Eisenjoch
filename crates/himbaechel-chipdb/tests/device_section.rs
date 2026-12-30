use himbaechel_chipdb::chipdb::fabric::{
    Fabric, FabricBel, FabricBelPin, FabricPip, FabricTileType,
};
use himbaechel_chipdb::chipdb::*;
use himbaechel_chipdb::device_section::*;
use himbaechel_chipdb::fasm_section::{self, with_fasm_section, FasmSection};
use himbaechel_chipdb::netlist::PortType;
use rstest::rstest;

const WIRES: [&str; 9] = ["N0", "N1", "I0", "I1", "O", "OL", "D", "Q", "NEAR"];
const FF: u32 = 2;

fn texts(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

fn wire(name: &str) -> usize {
    let found = WIRES.iter().position(|wire| *wire == name);
    found.expect("the tile type has the wire")
}

fn wires(names: &[&str]) -> Vec<u32> {
    names.iter().map(|name| wire(name) as u32).collect()
}

fn bel(name: &str, bel_type: &str, pins: &[(&str, &str, PortType)]) -> FabricBel {
    let pins = pins.iter().map(|&(name, at, direction)| FabricBelPin {
        name: name.to_owned(),
        wire: wire(at),
        direction,
    });
    FabricBel {
        name: name.to_owned(),
        bel_type: bel_type.to_owned(),
        pins: pins.collect(),
        ..FabricBel::default()
    }
}

/// A slot of a two-input LUT and a one-input LUT, and a flip-flop behind them.
fn fabric() -> Fabric {
    use PortType::{In, Out};
    let pip = |from, to| FabricPip {
        source: wire(from),
        destination: wire(to),
    };
    Fabric {
        tile_types: vec![FabricTileType {
            name: "LOGIC".to_owned(),
            wires: texts(&WIRES),
            pips: vec![
                pip("N0", "I0"),
                pip("N1", "I1"),
                pip("O", "D"),
                pip("OL", "D"),
                pip("N0", "NEAR"),
            ],
            bels: vec![
                bel(
                    "WIDE",
                    "LUT",
                    &[("A", "I0", In), ("B", "I1", In), ("F", "O", Out)],
                ),
                bel("NARROW", "LUT", &[("A", "I0", In), ("G", "OL", Out)]),
                bel("FF", "DFF", &[("D", "D", In), ("Q", "Q", Out)]),
                bel(
                    "CELL",
                    "LC",
                    &[("X", "N0", In), ("CK", "N0", In), ("F", "NEAR", Out)],
                ),
            ],
        }],
        grid: vec![vec![0]],
        ..Fabric::default()
    }
}

fn chip_data() -> ChipDb {
    ChipDb::from_bytes(&fabric().to_bytes(FormatVersion::V9)).expect("loads")
}

fn logic_cell() -> LogicCell {
    let pair = |from: &str, to: &str| (from.to_owned(), to.to_owned());
    let level = |name: &str| (name.to_owned(), true);
    LogicCell {
        bel_type: "LC".to_owned(),
        table: "INIT".to_owned(),
        inputs: texts(&["X"]),
        output: "F".to_owned(),
        register: "REG".to_owned(),
        optional_pins: vec![OptionalPin {
            pin: "CK".to_owned(),
            parameter: "REG".to_owned(),
            set: true,
            output: Some("F".to_owned()),
        }],
        timing_suffixes: vec![pair("REG", "FF")],
        tables: vec![TableCell {
            cell_type: "NOT".to_owned(),
            inputs: 1,
            settings: vec![level("FAST")],
            parameters: vec![pair("SPEED", "FAST")],
        }],
        registers: vec![RegisterCell {
            cell_type: "FLOP".to_owned(),
            data: "D".to_owned(),
            ports: vec![pair("C", "CK")],
            ties: vec![level("X")],
            settings: vec![level("SET")],
        }],
        configured: vec![ConfiguredCell {
            cell_type: "WHOLE".to_owned(),
            ports: vec![pair("CLOCK", "CK")],
        }],
        reserved_prefix: Some("N".to_owned()),
    }
}

fn section() -> DeviceSection {
    DeviceSection {
        logic_cells: vec![logic_cell()],
        clock_buffers: texts(&["DFF"]),
        sparse_switches: true,
        contexts: Some(Contexts {
            count: 2,
            crossing_wire_type: "NEXT".to_owned(),
        }),
        luts: vec![LutType {
            bel_type: "LUT".to_owned(),
            inputs: texts(&["A", "B"]),
            output: "F".to_owned(),
            lower_output: Some("G".to_owned()),
            table: "INIT".to_owned(),
            write_port: texts(&["WE"]),
            write_data: texts(&["DI"]),
            mode_attributes: texts(&["AS_RAM", "AS_SHIFT"]),
        }],
        tile_types: vec![TileType {
            chip_type: 0,
            sites: vec![Site {
                wires: wires(&["I0", "I1", "O", "OL", "D", "Q"]),
                variants: vec![
                    Variant::default(),
                    Variant {
                        bels: vec![FF],
                        pips: vec![3],
                    },
                ],
            }],
            lut_inputs: vec![wires(&["N0", "N1"])],
            blocked_pips: vec![4],
            chains: PipChains {
                starts: vec![0],
                middles: vec![1],
                ends: vec![2, 3],
            },
        }],
    }
}

fn names() -> FasmSection {
    FasmSection {
        known_ids: vec![],
        parts: texts(&["part"]),
        tiles: vec![fasm_section::Tile {
            name: "X0Y0".to_owned(),
            tile_type: 0,
            sites: vec![],
        }],
        tile_types: vec![fasm_section::TileType {
            chip_type: 0,
            pips: vec![None; 5],
            sites: vec![],
            features: vec![],
        }],
    }
}

#[test]
fn a_section_reads_back_as_it_was_written() {
    let bytes = with_device_section(&chip_data(), &section()).expect("fits");
    let chipdb = ChipDb::from_bytes(&bytes).expect("loads");
    assert_eq!(chipdb.device(), Some(&section()));
    assert_eq!(chip_data().device(), None);
}

fn with_device(chipdb: &ChipDb, section: &DeviceSection) -> ChipDb {
    let bytes = with_device_section(chipdb, section).expect("the section fits");
    ChipDb::from_bytes(&bytes).expect("loads")
}

fn with_names(chipdb: &ChipDb) -> ChipDb {
    let bytes = with_fasm_section(chipdb.bytes(), &names()).expect("the names fit");
    ChipDb::from_bytes(&bytes).expect("loads")
}

#[test]
fn the_fasm_section_and_the_device_section_survive_each_other() {
    let device_first = with_names(&with_device(&chip_data(), &section()));
    let names_first = with_device(&with_names(&chip_data()), &section());
    assert_eq!(device_first.bytes(), names_first.bytes());
    assert_eq!(names_first.device(), Some(&section()));
    assert_eq!(names_first.fasm(), Some(&names()));

    let replaced = with_device(&names_first, &DeviceSection::default());
    assert_eq!(replaced.device(), Some(&DeviceSection::default()));
    assert_eq!(replaced.fasm(), Some(&names()));
    assert_eq!(
        with_device(&replaced, &section()).bytes(),
        names_first.bytes()
    );
}

type Change = fn(&mut DeviceSection);

fn site(section: &mut DeviceSection) -> &mut Site {
    &mut section.tile_types[0].sites[0]
}

#[rstest]
#[case::two_lut_types(|s: &mut DeviceSection| s.luts.push(s.luts[0].clone()), "describes LUT type LUT twice")]
#[case::two_roles(|s: &mut DeviceSection| s.luts[0].write_data = texts(&["A"]), "gives pin A two roles")]
#[case::no_role(|s: &mut DeviceSection| s.luts[0].inputs = texts(&["A"]), "gives its input pin B no role")]
#[case::other_first_input(|s: &mut DeviceSection| s.luts[0].inputs.reverse(), "BEL NARROW of tile type LOGIC is a LUT without")]
#[case::other_output(|s: &mut DeviceSection| s.luts[0].lower_output = None, "BEL NARROW of tile type LOGIC is a LUT without")]
#[case::two_tile_types(|s: &mut DeviceSection| s.tile_types.push(TileType::default()), "describes tile type LOGIC twice")]
#[case::wire_in_two_sites(|s: &mut DeviceSection| s.tile_types[0].sites.push(Site { wires: wires(&["Q"]), variants: vec![] }), "wire Q of tile type LOGIC is in two sites")]
#[case::slot_in_a_site(|s: &mut DeviceSection| site(s).wires.extend(wires(&["N0"])), "wire N0 of tile type LOGIC is in two sites")]
#[case::bel_across_the_edge(|s: &mut DeviceSection| { site(s).wires.pop(); }, "BEL FF of tile type LOGIC has pins inside and outside")]
#[case::pip_between_sites(|s: &mut DeviceSection| { s.tile_types[0].sites = [&["I0", "I1", "O", "OL"][..], &["D", "Q"]].map(|names| Site { wires: wires(names), variants: vec![] }).into() }, "PIP 2 of tile type LOGIC connects two sites")]
#[case::bel_in_two_variants(|s: &mut DeviceSection| site(s).variants[0].bels.push(FF), "has BEL FF, which is not in the site")]
#[case::entry_in_a_variant(|s: &mut DeviceSection| site(s).variants[0].pips.push(0), "has PIP 0, which is not in the site")]
#[case::short_slot(|s: &mut DeviceSection| { s.tile_types[0].lut_inputs[0].pop(); }, "LUT slot 0 of tile type LOGIC has 1 input wires")]
#[case::clock_buffer_without_a_bel(|s: &mut DeviceSection| s.clock_buffers = texts(&["BUF"]), "names BEL type BUF, which no tile has")]
#[case::logic_cell_without_a_bel(|s: &mut DeviceSection| s.logic_cells[0].bel_type = "CELL".to_owned(), "names BEL type CELL, which no tile has")]
#[case::logic_cell_without_a_pin(|s: &mut DeviceSection| s.logic_cells[0].registers[0].ports[0].1 = "CE".to_owned(), "logic cell LC needs pin CE")]
#[case::cell_type_twice(|s: &mut DeviceSection| s.logic_cells[0].configured[0].cell_type = "NOT".to_owned(), "take cell type NOT twice")]
#[case::wide_table(|s: &mut DeviceSection| s.logic_cells[0].tables[0].inputs = 2, "cell type NOT has a table of 2 inputs, and its logic cell has 1")]
#[case::one_context(|s: &mut DeviceSection| s.contexts.as_mut().expect("has contexts").count = 1, "has 1 contexts")]
#[case::pip_twice_in_a_chain(|s: &mut DeviceSection| s.tile_types[0].chains.ends.push(0), "PIP 0 of tile type LOGIC has two places in a PIP chain")]
#[case::wire_out_of_range(|s: &mut DeviceSection| site(s).wires.push(9), "device_section.tile_types[0].sites[0].wires[6]")]
#[case::pip_out_of_range(|s: &mut DeviceSection| s.tile_types[0].blocked_pips.push(5), "device_section.tile_types[0].blocked_pips[1]")]
fn a_section_that_contradicts_the_chip_data_is_refused(
    #[case] change: Change,
    #[case] condition: &str,
) {
    let mut section = section();
    change(&mut section);
    let error = with_device_section(&chip_data(), &section).expect_err("the section is wrong");
    assert!(error.to_string().contains(condition), "{error}");
}
