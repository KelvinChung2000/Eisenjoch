use super::{
    FeatureRow, PipFasm, PipRow, chip_tile_type, fasm_features, fasm_pips, feature, lut, named,
    options, pin, pip, position, site, texts, unnamed, word,
};
use himbaechel_chipdb::chipdb::FormatVersion;
use himbaechel_chipdb::chipdb::fabric::{Fabric, FabricWire};
use himbaechel_chipdb::fasm_section::PinDirection::{Input, Output};
use himbaechel_chipdb::fasm_section::PipKind::{Always, Programmable};
use himbaechel_chipdb::fasm_section::{FasmSection, Site, Tile, TileType, with_fasm_section};

const WIRES: &[&str] = &[
    "IN", "I0", "I1", "I2", "I3", "O", "D", "Q", "OUT", "SPINE", "CLK",
];

const PIPS: &[PipRow] = &[
    pip("IN", "I0", named(Programmable, "IN.I0")),
    pip("IN", "I3", named(Programmable, "IN.I3")),
    pip("OUT", "I1", named(Programmable, "OUT.I1")),
    INSIDE_THE_LUT,
    pip("O", "D", unnamed(Always)),
    pip("Q", "OUT", named(Programmable, "Q.OUT")),
    pip(
        "O",
        "OUT",
        PipFasm {
            needs: &["A.FF.BYPASS", "OUT.DRIVE"],
            ..named(Programmable, "O.OUT")
        },
    ),
    pip(
        "SPINE",
        "CLK",
        PipFasm {
            elsewhere: true,
            ..named(Programmable, "SPINE.CLK")
        },
    ),
];

const INSIDE_THE_LUT: PipRow = PipRow {
    source: "I0",
    destination: "O",
    fasm: None,
};

const FEATURES: &[FeatureRow] = &[
    feature("IN.I0", 1, &[(0, 0, true)]),
    feature("IN.I3", 1, &[(0, 1, true)]),
    feature("OUT.I1", 1, &[(0, 2, true)]),
    feature("Q.OUT", 1, &[(0, 3, true)]),
    feature("O.OUT", 1, &[(0, 4, true)]),
    feature("SPINE.CLK", 1, &[(0, 8, true)]),
    feature("OUT.DRIVE", 1, &[(0, 5, true)]),
    feature("A.INIT", 16, &[(0, 16, true), (15, 31, true)]),
    feature("A.FF.ENABLE", 1, &[(0, 6, true)]),
    feature("A.FF.BYPASS", 1, &[(0, 7, true)]),
];

fn chip_data(version: FormatVersion) -> Vec<u8> {
    let wire = |name| position(WIRES.iter().copied(), name);
    let link = |from, to| {
        vec![
            FabricWire {
                tile: from,
                wire: wire("OUT"),
            },
            FabricWire {
                tile: to,
                wire: wire("IN"),
            },
        ]
    };
    Fabric {
        known_ids: texts(&["LOGIC", "OUT"]),
        tile_types: vec![chip_tile_type("LOGIC", WIRES, PIPS)],
        grid: vec![vec![0, 0]],
        nodes: vec![link(0, 1), link(1, 0)],
    }
    .to_bytes(version)
}

fn tile(name: &str) -> Tile {
    Tile {
        name: name.to_owned(),
        tile_type: 0,
        sites: vec![format!("{name}.A"), format!("{name}.A.FF")],
    }
}

/// Two equal tiles in a ring. The output of each drives the input of the other. A LUT has
/// four inputs, and a feature names the source of a PIP first. `SPINE -> CLK` also needs features elsewhere.
pub fn file(version: FormatVersion) -> Vec<u8> {
    let switch = |name, feature| options(FEATURES, name, &[("ON", &[feature]), ("OFF", &[])]);
    let section = FasmSection {
        known_ids: texts(&["LOGIC", "OUT"]),
        parts: texts(&["part-a", "part-b"]),
        tiles: vec![tile("X0Y0"), tile("X1Y0")],
        tile_types: vec![TileType {
            chip_type: 0,
            pips: fasm_pips(PIPS, FEATURES),
            sites: vec![
                Site {
                    luts: vec![lut(
                        FEATURES,
                        "LUT",
                        "A.INIT",
                        &[("O", &["I0", "I1", "I2", "I3"])],
                    )],
                    settings: vec![word(FEATURES, "INIT", "A.INIT")],
                    ..site(
                        "LUT4",
                        Some("A"),
                        WIRES,
                        &[
                            pin("I0", "I0", Input),
                            pin("I1", "I1", Input),
                            pin("I2", "I2", Input),
                            pin("I3", "I3", Input),
                            pin("O", "O", Output),
                        ],
                    )
                },
                Site {
                    settings: vec![
                        switch("ENABLE", "A.FF.ENABLE"),
                        switch("BYPASS", "A.FF.BYPASS"),
                    ],
                    ..site(
                        "FF",
                        Some("A.FF"),
                        WIRES,
                        &[pin("D", "D", Input), pin("Q", "Q", Output)],
                    )
                },
            ],
            features: fasm_features(FEATURES),
        }],
    };
    with_fasm_section(&chip_data(version), &section).expect("the names fit the chip data")
}
