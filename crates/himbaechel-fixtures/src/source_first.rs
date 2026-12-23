use super::grid::Grid;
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

const PAD_WIRES: &[&str] = &[
    "PAD_OUT", "TWIN0", "TWIN1", "MEET", "TAP", "TAP_OUT", "MIX_I0", "MIX_I1",
];

const MIX: u32 = 2;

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

const PAD_PIPS: &[PipRow] = &[
    pip("PAD_OUT", "TWIN0", unnamed(Always)),
    pip("TWIN0", "MEET", named(Programmable, "TWIN0.MEET")),
    pip("TWIN1", "MEET", named(Programmable, "TWIN1.MEET")),
    pip("TWIN0", "TAP", named(Programmable, "TWIN0.TAP")),
    pip(
        "TAP",
        "TAP_OUT",
        PipFasm {
            through: Some(MIX),
            needs: &["M.BYPASS"],
            ..unnamed(Programmable)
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

const PAD_FEATURES: &[FeatureRow] = &[
    feature("TWIN0.MEET", 1, &[(0, 50, true), (0, 51, false)]),
    feature("TWIN1.MEET", 1, &[(0, 50, false), (0, 51, true)]),
    feature("TWIN0.TAP", 1, &[(0, 52, true)]),
    feature("CLOCK.RISING", 1, &[(0, 53, true)]),
    feature("CLOCK.FALLING", 1, &[(0, 53, false), (0, 54, true)]),
    feature("CLOCK.GATED", 1, &[(0, 50, false), (0, 51, true)]),
    feature("M.INIT", 8, &[(0, 55, true), (5, 56, true)]),
    feature("M.L0", 1, &[(0, 57, true)]),
    feature("M.L1", 1, &[(0, 58, true)]),
    feature("M.BYPASS", 1, &[(0, 59, true)]),
    feature("P.FAST", 1, &[(0, 60, true)]),
    feature("P.SLOW", 1, &[(0, 61, true)]),
    feature("P.KEEPER", 1, &[(0, 62, true)]),
];

/// The rows of the fabric.
struct Rows {
    wires: Vec<&'static str>,
    pips: Vec<PipRow>,
    features: Vec<FeatureRow>,
    has_pads: bool,
}

fn chip_data(version: FormatVersion, rows: &Rows) -> Vec<u8> {
    let wire = |name| position(rows.wires.iter().copied(), name);
    let fabric_wire = |tile, name| FabricWire {
        tile,
        wire: wire(name),
    };
    let link = |from, to| vec![fabric_wire(from, "OUT"), fabric_wire(to, "IN")];
    let mut nodes = vec![link(0, 1), link(1, 0)];
    if rows.has_pads {
        nodes.extend([0, 1].map(|tile| {
            ["TWIN0", "TWIN1"]
                .map(|name| fabric_wire(tile, name))
                .to_vec()
        }));
    }
    Fabric {
        known_ids: texts(&["LOGIC", "OUT"]),
        tile_types: vec![chip_tile_type("LOGIC", &rows.wires, &rows.pips)],
        grid: vec![vec![0, 0]],
        nodes,
    }
    .to_bytes(version)
}

fn tile_sites(tile: &str, sites: &[&str]) -> Vec<String> {
    sites.iter().map(|site| format!("{tile}.{site}")).collect()
}

fn tile(name: &str, sites: &[&str]) -> Tile {
    Tile {
        name: name.to_owned(),
        tile_type: 0,
        sites: tile_sites(name, sites),
    }
}

/// The sites that have settings with several features, and a path that is no LUT.
fn pad_sites(
    Rows {
        wires, features, ..
    }: &Rows,
) -> Vec<Site> {
    let clock_edge = || {
        options(
            features,
            "CLOCK",
            &[
                ("RISING", &["CLOCK.RISING"]),
                ("FALLING", &["CLOCK.FALLING"]),
            ],
        )
    };
    vec![
        Site {
            luts: vec![lut(
                features,
                "TABLE",
                "M.INIT",
                &[("LOW", &["I0", "I1"], 0), ("HIGH", &["I1", "I0"], 4)],
            )],
            settings: vec![
                clock_edge(),
                word(features, "TABLE", "M.INIT"),
                options(
                    features,
                    "LEVEL",
                    &[("1.0", &[]), ("1.8", &["M.L0", "M.L1"])],
                ),
            ],
            ..site(
                "MIX",
                Some("M"),
                wires,
                &[
                    pin("I", "TAP", Input),
                    pin("O", "TAP_OUT", Output),
                    pin("I0", "MIX_I0", Input),
                    pin("I1", "MIX_I1", Input),
                ],
            )
        },
        Site {
            settings: vec![
                clock_edge(),
                options(
                    features,
                    "SPEED",
                    &[("FAST", &["P.FAST"]), ("SLOW", &["P.SLOW"])],
                ),
                options(features, "PULL", &[("KEEPER", &["P.KEEPER"])]),
                options(features, "HOLD", &[("ON", &["P.KEEPER"]), ("false", &[])]),
                options(features, "in", &[("ON", &["P.KEEPER"])]),
            ],
            ..site(
                "PAD",
                Some("P"),
                wires,
                &[pin("D", "MEET", Input), pin("Z", "PAD_OUT", Output)],
            )
        },
    ]
}

/// Two equal tiles in a ring. The output of each drives the input of the other. A LUT has
/// four inputs, and a feature names the source of a PIP first. `SPINE -> CLK` also needs features elsewhere.
pub fn file(version: FormatVersion) -> Vec<u8> {
    let rows = Rows {
        wires: WIRES.to_vec(),
        pips: PIPS.to_vec(),
        features: FEATURES.to_vec(),
        has_pads: false,
    };
    named_file(version, &rows)
}

/// The fabric of [`file`] with a `MIX` and a `PAD` site in each tile, as `two_tile` has.
pub fn file_with_pads(version: FormatVersion) -> Vec<u8> {
    named_file(version, &rows_with_pads())
}

/// Six tiles in a row, the inner ones with the names of [`file_with_pads`].
pub fn grid(version: FormatVersion) -> Vec<u8> {
    let rows = rows_with_pads();
    let tile_names = ["X0Y0", "X1Y0", "X2Y0", "X3Y0", "X4Y0", "X5Y0"];
    let sites = |tile: usize| tile_sites(tile_names[tile], &SITES_WITH_PADS);
    let first = tile_sites(tile_names[0], &["K0", "K1", "M"]);
    let knobs = tile_sites(tile_names[5], &["K0", "K1", "K2"]);
    Grid {
        is_row: true,
        part: "part-b",
        wires: &rows.wires,
        pips: &rows.pips,
        inner: tile_type(&rows),
        twins: &[["TWIN0", "TWIN1"]],
        tile_names,
        sites: [first, sites(1), sites(2), sites(3), sites(4), knobs],
    }
    .file(version)
}

const SITES_WITH_PADS: [&str; 4] = ["A", "A.FF", "M", "P"];

fn rows_with_pads() -> Rows {
    Rows {
        wires: [WIRES, PAD_WIRES].concat(),
        pips: [PIPS, PAD_PIPS].concat(),
        features: [FEATURES, PAD_FEATURES].concat(),
        has_pads: true,
    }
}

fn tile_type(rows: &Rows) -> TileType {
    let Rows {
        wires, features, ..
    } = rows;
    let switch = |name, feature| options(features, name, &[("ON", &[feature]), ("OFF", &[])]);
    let mut sites = vec![
        Site {
            luts: vec![lut(
                features,
                "LUT",
                "A.INIT",
                &[("O", &["I0", "I1", "I2", "I3"], 0)],
            )],
            settings: vec![word(features, "INIT", "A.INIT")],
            ..site(
                "LUT4",
                Some("A"),
                wires,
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
                wires,
                &[pin("D", "D", Input), pin("Q", "Q", Output)],
            )
        },
    ];
    if rows.has_pads {
        sites.extend(pad_sites(rows));
    }
    TileType {
        chip_type: 0,
        pips: fasm_pips(&rows.pips, features),
        sites,
        features: fasm_features(features),
    }
}

fn named_file(version: FormatVersion, rows: &Rows) -> Vec<u8> {
    let site_names = &SITES_WITH_PADS[..if rows.has_pads { 4 } else { 2 }];
    let section = FasmSection {
        known_ids: texts(&["LOGIC", "OUT"]),
        parts: texts(&["part-a", "part-b"]),
        tiles: vec![tile("X0Y0", site_names), tile("X1Y0", site_names)],
        tile_types: vec![tile_type(rows)],
    };
    with_fasm_section(&chip_data(version, rows), &section).expect("the names fit the chip data")
}
