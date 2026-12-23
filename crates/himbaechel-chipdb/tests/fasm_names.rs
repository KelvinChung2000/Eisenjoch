use himbaechel_chipdb::chipdb::fabric::{Fabric, FabricPip, FabricTileType};
use himbaechel_chipdb::chipdb::{ChipDb, FormatVersion};
use himbaechel_chipdb::fasm_names::*;
use himbaechel_chipdb::fasm_section::{self as section, FasmSection, with_fasm_section};
use rstest::rstest;

fn texts(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

/// `SWITCH` at X0Y0 and X1Y1, `LOGIC` at X1Y0 and X0Y1. `LOGIC` has two PIPs with the same ends.
fn chip_data() -> Vec<u8> {
    let pip = |source, destination| FabricPip {
        source,
        destination,
    };
    Fabric {
        known_ids: texts(&["CLK"]),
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
                pips: vec![pip(0, 1), pip(1, 0), pip(1, 0)],
                bels: vec![],
            },
        ],
        grid: vec![vec![0, 1], vec![1, 0]],
        nodes: vec![],
    }
    .to_bytes(FormatVersion::V6)
}

fn ends(source: &str, destination: &str) -> (String, String) {
    (source.to_owned(), destination.to_owned())
}

fn pip(kind: PipKind, feature: Option<&str>) -> Pip {
    Pip {
        kind,
        feature: feature.map(str::to_owned),
        needs: vec![],
        through: None,
        needs_other_tiles: false,
    }
}

fn feature(name: &str) -> Feature {
    Feature {
        name: name.to_owned(),
        width: 1,
        bits: vec![Bit {
            address: 0,
            number: u32::MAX,
            value: true,
        }],
    }
}

fn switch(prefix: &str) -> TileType {
    let from_in = format!("{prefix}.IN");
    TileType {
        chip_type: "SWITCH".to_owned(),
        pips: [
            (
                ends("IN", "OUT"),
                Some(pip(PipKind::Programmable, Some(&from_in))),
            ),
            (ends("CLK", "OUT"), Some(pip(PipKind::Always, None))),
            (
                ends("IN", "CLK"),
                Some(Pip {
                    needs: texts(&["ENABLE", &from_in]),
                    needs_other_tiles: true,
                    ..pip(PipKind::Hint, Some("CLK.IN"))
                }),
            ),
        ]
        .into(),
        sites: vec![],
        features: vec![feature("ENABLE"), feature("CLK.IN"), feature(&from_in)],
    }
}

fn init() -> Feature {
    Feature {
        width: 2,
        ..feature("A.INIT")
    }
}

fn lut_output() -> LutOutput {
    LutOutput {
        name: "O".to_owned(),
        inputs: texts(&["I0"]),
        first_bit: 0,
    }
}

fn logic() -> TileType {
    let pin = |name: &str, wire: &str, direction, constant| Pin {
        name: name.to_owned(),
        wire: wire.to_owned(),
        direction,
        constant,
    };
    TileType {
        chip_type: "LOGIC".to_owned(),
        pips: [
            (ends("F", "A"), None),
            (
                ends("A", "F"),
                Some(Pip {
                    through: Some(0),
                    ..pip(PipKind::Undocumented, None)
                }),
            ),
        ]
        .into(),
        sites: vec![Site {
            site_type: "LUT1".to_owned(),
            prefix: Some("A".to_owned()),
            pins: vec![
                pin("O", "F", PinDirection::Output, Some(Constant::Vcc)),
                pin("I0", "A", PinDirection::Input, None),
            ],
            luts: vec![Lut {
                name: "LUT".to_owned(),
                init: "A.INIT".to_owned(),
                outputs: vec![lut_output()],
            }],
            settings: vec![
                Setting {
                    name: "INIT".to_owned(),
                    value: SettingKind::Word("A.INIT".to_owned()),
                },
                Setting {
                    name: "EN".to_owned(),
                    value: SettingKind::Options(vec![
                        ("OFF".to_owned(), vec![]),
                        ("ON".to_owned(), texts(&["A.EN", "A.CLK"])),
                    ]),
                },
            ],
        }],
        features: vec![feature("A.CLK"), feature("A.EN"), init()],
    }
}

fn tile(name: &str, tile_type: &str, sites: &[&str]) -> Tile {
    Tile {
        name: name.to_owned(),
        tile_type: tile_type.to_owned(),
        sites: texts(sites),
    }
}

fn names() -> FasmNames {
    FasmNames {
        known_ids: texts(&["CLK"]),
        parts: texts(&["part"]),
        tile_types: [
            ("left".to_owned(), switch("LEFT")),
            ("logic".to_owned(), logic()),
            ("right".to_owned(), switch("RIGHT")),
        ]
        .into(),
        tiles: [
            ((1, 1), tile("X1Y1", "right", &[])),
            ((0, 1), tile("X0Y1", "logic", &["X0Y1.A"])),
            ((1, 0), tile("X1Y0", "logic", &["X1Y0.A"])),
            ((0, 0), tile("X0Y0", "left", &[])),
        ]
        .into(),
    }
}

fn switch_section(prefix: &str) -> section::TileType {
    let pip = |kind, feature| section::Pip {
        kind,
        elsewhere: false,
        through: None,
        feature,
        needs: vec![],
    };
    section::TileType {
        chip_type: 0,
        pips: vec![
            Some(section::Pip {
                needs: vec![0, 2],
                elsewhere: true,
                ..pip(PipKind::Hint, Some(1))
            }),
            Some(pip(PipKind::Always, None)),
            Some(pip(PipKind::Programmable, Some(2))),
        ],
        sites: vec![],
        features: vec![
            feature("ENABLE"),
            feature("CLK.IN"),
            feature(&format!("{prefix}.IN")),
        ],
    }
}

fn expected_section() -> FasmSection {
    let tile = |name: &str, tile_type, sites: &[&str]| section::Tile {
        name: name.to_owned(),
        tile_type,
        sites: texts(sites),
    };
    FasmSection {
        known_ids: texts(&["CLK"]),
        parts: texts(&["part"]),
        tiles: vec![
            tile("X0Y0", 0, &[]),
            tile("X1Y0", 1, &["X1Y0.A"]),
            tile("X0Y1", 1, &["X0Y1.A"]),
            tile("X1Y1", 2, &[]),
        ],
        tile_types: vec![
            switch_section("LEFT"),
            section::TileType {
                chip_type: 1,
                pips: vec![
                    Some(section::Pip {
                        kind: PipKind::Undocumented,
                        elsewhere: false,
                        through: Some(0),
                        feature: None,
                        needs: vec![],
                    }),
                    None,
                    None,
                ],
                sites: vec![section::Site {
                    site_type: "LUT1".to_owned(),
                    prefix: Some("A".to_owned()),
                    pins: vec![
                        section::Pin {
                            name: "O".to_owned(),
                            wire: 1,
                            direction: PinDirection::Output,
                            constant: Some(Constant::Vcc),
                        },
                        section::Pin {
                            name: "I0".to_owned(),
                            wire: 0,
                            direction: PinDirection::Input,
                            constant: None,
                        },
                    ],
                    luts: vec![section::Lut {
                        name: "LUT".to_owned(),
                        init: 2,
                        outputs: vec![lut_output()],
                    }],
                    settings: vec![
                        section::Setting {
                            name: "INIT".to_owned(),
                            value: section::SettingKind::Word(2),
                        },
                        section::Setting {
                            name: "EN".to_owned(),
                            value: section::SettingKind::Options(vec![
                                ("OFF".to_owned(), vec![]),
                                ("ON".to_owned(), vec![1, 0]),
                            ]),
                        },
                    ],
                }],
                features: vec![feature("A.CLK"), feature("A.EN"), init()],
            },
            switch_section("RIGHT"),
        ],
    }
}

#[test]
fn names_become_the_indices_of_the_chip_data() {
    let bytes = with_fasm_names(&chip_data(), &names()).unwrap();
    let chipdb = ChipDb::from_bytes(&bytes).unwrap();
    assert_eq!(chipdb.fasm(), Some(&expected_section()));
}

#[test]
fn names_replace_a_section_that_is_already_there() {
    let old = FasmSection {
        parts: texts(&["another-part"]),
        ..expected_section()
    };
    let named = with_fasm_section(&chip_data(), &old).unwrap();
    assert_eq!(
        with_fasm_names(&named, &names()).unwrap(),
        with_fasm_names(&chip_data(), &names()).unwrap()
    );
}

#[rstest]
#[case::unknown_chip_type(
    |n: &mut FasmNames| n.tile_types["left"].chip_type = "SWITCHES".to_owned(),
    "tile type left has the chip tile type SWITCHES, which the chip data does not have. Use the \
     name of a tile type of the chip data."
)]
#[case::missing_pip(
    |n: &mut FasmNames| { n.tile_types["right"].pips.swap_remove(&ends("CLK", "OUT")); },
    "tile type right has no entry for the PIP from CLK to OUT. Add the PIP, and give it no name if \
     it is inside a site."
)]
#[case::missing_internal_pip(
    |n: &mut FasmNames| { n.tile_types["logic"].pips.swap_remove(&ends("F", "A")); },
    "tile type logic has no entry for the PIP from F to A. Add the PIP, and give it no name if it \
     is inside a site."
)]
#[case::unknown_pip(
    |n: &mut FasmNames| { n.tile_types["left"].pips.insert(ends("OUT", "IN"), None); },
    "tile type left has an entry for a PIP from OUT to IN, which the chip data does not have. \
     Remove the entry or correct its wires."
)]
#[case::pip_on_an_unknown_wire(
    |n: &mut FasmNames| { n.tile_types["left"].pips.insert(ends("IN", "OUTPUT"), None); },
    "tile type left has an entry for a PIP from IN to OUTPUT, which the chip data does not have. \
     Remove the entry or correct its wires."
)]
#[case::two_named_pips_with_the_same_ends(
    |n: &mut FasmNames| {
        n.tile_types["logic"].pips[&ends("F", "A")] = Some(pip(PipKind::Always, None));
    },
    "tile type LOGIC has two PIPs from F to A that FASM can name. Correct the chip database \
     generator."
)]
#[case::unknown_naming_feature(
    |n: &mut FasmNames| {
        n.tile_types["left"].pips[&ends("IN", "OUT")] = Some(pip(PipKind::Hint, Some("OUT")));
    },
    "the PIP from IN to OUT of tile type left uses feature OUT, which the tile type does not have. \
     Add it to the features of the tile type."
)]
#[case::unknown_needed_feature(
    |n: &mut FasmNames| { n.tile_types["right"].features.remove(0); },
    "the PIP from IN to CLK of tile type right uses feature ENABLE, which the tile type does not \
     have. Add it to the features of the tile type."
)]
#[case::unknown_site(
    |n: &mut FasmNames| {
        let pip = &mut n.tile_types["logic"].pips[&ends("A", "F")];
        pip.as_mut().unwrap().through = Some(1);
    },
    "the PIP from A to F of tile type logic passes through site 1, and the number of sites is 1. \
     Use a lower index."
)]
#[case::unknown_wire(
    |n: &mut FasmNames| n.tile_types["logic"].sites[0].pins[1].wire = "IN".to_owned(),
    "pin I0 of a LUT1 site of tile type logic is on wire IN, which the chip data does not have. \
     Use the name of a wire of the tile type."
)]
#[case::unknown_lut_feature(
    |n: &mut FasmNames| n.tile_types["logic"].sites[0].luts[0].init = "INIT".to_owned(),
    "LUT LUT of a LUT1 site of tile type logic uses feature INIT, which the tile type does not \
     have. Add it to the features of the tile type."
)]
#[case::unknown_word_feature(
    |n: &mut FasmNames| {
        let word = SettingKind::Word("A.INITIAL".to_owned());
        n.tile_types["logic"].sites[0].settings[0].value = word;
    },
    "setting INIT of a LUT1 site of tile type logic uses feature A.INITIAL, which the tile type \
     does not have. Add it to the features of the tile type."
)]
#[case::unknown_option_feature(
    |n: &mut FasmNames| { n.tile_types["logic"].features.remove(0); },
    "setting EN of a LUT1 site of tile type logic uses feature A.CLK, which the tile type does not \
     have. Add it to the features of the tile type."
)]
#[case::missing_tile(
    |n: &mut FasmNames| { n.tiles.swap_remove(&(1, 0)); },
    "the tile at X1Y0 has no FASM names. Add an entry for each tile of the grid."
)]
#[case::unknown_tile(
    |n: &mut FasmNames| { n.tiles.insert((-1, 0), tile("OUTSIDE", "left", &[])); },
    "tile OUTSIDE is at X-1Y0, outside the grid of 2 by 2 tiles. Remove the entry or correct its \
     place."
)]
#[case::unknown_tile_type(
    |n: &mut FasmNames| n.tiles[&(1, 0)].tile_type = "LOGIC".to_owned(),
    "tile X1Y0 has tile type LOGIC, which the FASM names do not have. Add the tile type or correct \
     the key."
)]
#[case::tile_type_of_another_chip_type(
    |n: &mut FasmNames| n.tiles[&(0, 0)] = tile("X0Y0", "logic", &["X0Y0.A"]),
    "the FASM section gives tile X0Y0 the chip tile type LOGIC, and the chip data gives it SWITCH. \
     Regenerate the chip database."
)]
fn names_that_do_not_fit_the_chip_data_are_rejected(
    #[case] change: fn(&mut FasmNames),
    #[case] expected: &str,
) {
    let mut names = names();
    change(&mut names);
    let error = with_fasm_names(&chip_data(), &names).expect_err("the names do not fit");
    assert_eq!(error.to_string(), expected);
}
