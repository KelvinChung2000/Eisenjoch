use super::grid::Grid;
use super::{
    FeatureRow, Names, PinRow, PipFasm, PipRow, chip_tile_type, fasm_features, fasm_pips, feature,
    named, pin, pip, position, site, texts, undocumented_pips, unnamed,
};
use himbaechel_chipdb::chipdb::FormatVersion;
use himbaechel_chipdb::chipdb::fabric::{Fabric, FabricWire};
use himbaechel_chipdb::fasm_section::PinDirection::{Input, Output};
use himbaechel_chipdb::fasm_section::PipKind::{Always, Default, Hint, Programmable, Undocumented};
use himbaechel_chipdb::fasm_section::{
    Constant, FasmSection, Site, Tile, TileType, with_fasm_section,
};

const WIRES: &[&str] = &[
    "A",
    "B",
    "C",
    "GND",
    "VCC",
    "LONG0",
    "LONG1",
    "CLK_IN",
    "CLK_OUT",
    "SPINE",
    "LUT_IN",
    "LUT_OUT",
    "LUT_IN2",
    "PAD_OUT",
    "TWIN0",
    "TWIN1",
    "MEET",
    "TAP",
    "TAP_OUT",
    "MIX_I0",
    "MIX_I1",
    "STRAP",
    "STRAP_OUT",
];

const BUFHCE: u32 = 1;
const SECOND_SLICE: u32 = 3;
const MIX: u32 = 4;

const PIPS: &[PipRow] = &[
    pip("A", "B", named(Programmable, "B.A")),
    pip("B", "C", named(Always, "C.B")),
    pip("VCC", "B", named(Default, "B.VCC")),
    pip("GND", "B", named(Programmable, "B.GND")),
    pip("A", "C", named(Hint, "C.A")),
    pip("VCC", "C", unnamed(Undocumented)),
    pip("LONG0", "LONG1", named(Programmable, "LONG1.LONG0")),
    pip("LONG1", "LONG0", named(Programmable, "LONG0.LONG1")),
    pip(
        "CLK_IN",
        "CLK_OUT",
        PipFasm {
            through: Some(BUFHCE),
            needs: &["BUFHCE.BUFHCE_X1Y1.IN_USE", "BUFHCE.BUFHCE_X1Y1.ZINV_CE"],
            ..unnamed(Programmable)
        },
    ),
    pip(
        "LUT_IN",
        "LUT_OUT",
        PipFasm {
            through: Some(SECOND_SLICE),
            ..unnamed(Undocumented)
        },
    ),
    pip("VCC", "LUT_IN2", named(Programmable, "LUT_IN2.VCC")),
    pip("GND", "LUT_IN2", named(Programmable, "LUT_IN2.GND")),
    pip("LUT_OUT", "CLK_IN", named(Always, "CLK_IN.LUT_OUT")),
    pip("CLK_OUT", "SPINE", named(Programmable, "SPINE.CLK_OUT")),
    pip("PAD_OUT", "TWIN0", unnamed(Always)),
    pip("TWIN0", "MEET", named(Programmable, "MEET.TWIN0")),
    pip("TWIN1", "MEET", named(Programmable, "MEET.TWIN1")),
    pip("TWIN0", "TAP", named(Programmable, "TAP.TWIN0")),
    pip(
        "TAP",
        "TAP_OUT",
        PipFasm {
            through: Some(MIX),
            needs: &["MIX_Y0.BYPASS"],
            ..unnamed(Programmable)
        },
    ),
    pip("STRAP", "STRAP_OUT", named(Programmable, "STRAP_OUT.STRAP")),
];

const FF_ZINI: FeatureRow = feature("FF.ZINI", 1, &[(0, 40, true)]);

const INT_FEATURES: &[FeatureRow] = &[
    feature("B.A", 1, &[(0, 1, true), (0, 2, false)]),
    feature("B.GND", 1, &[(0, 7, true)]),
    feature("LONG1.LONG0", 1, &[(0, 3, true)]),
    feature("LONG0.LONG1", 1, &[(0, 4, true)]),
    feature("SPINE.CLK_OUT", 1, &[(0, 13, true)]),
    feature("LUT.INIT", 2, &[(0, 5, true), (1, 6, true)]),
    FF_ZINI,
    feature("SLICEL_X0.AFF.ZINI", 1, &[(0, 8, true)]),
    feature(
        "SLICEL_X1.ALUT.INIT",
        4,
        &[(0, 9, true), (1, 10, true), (2, 14, true), (3, 15, true)],
    ),
    feature("BUFHCE.BUFHCE_X1Y1.IN_USE", 1, &[(0, 11, true)]),
    feature("BUFHCE.BUFHCE_X1Y1.ZINV_CE", 1, &[(0, 12, true)]),
    feature("SLICEL_X0.AFFMUX.O6", 1, &[(0, 16, true), (0, 17, false)]),
    feature("SLICEL_X0.AFFMUX.O5", 1, &[(0, 16, false), (0, 17, true)]),
    feature("C.B", 1, &[]),
    feature("B.VCC", 1, &[]),
    feature("C.A", 1, &[]),
    feature("CLK_IN.LUT_OUT", 1, &[]),
    feature("MEET.TWIN0", 1, &[(0, 50, true), (0, 51, false)]),
    feature("MEET.TWIN1", 1, &[(0, 50, false), (0, 51, true)]),
    feature("TAP.TWIN0", 1, &[(0, 52, true)]),
    feature("CLOCK.RISING", 1, &[(0, 53, true)]),
    feature("CLOCK.FALLING", 1, &[(0, 53, false), (0, 54, true)]),
    feature("CLOCK.GATED", 1, &[(0, 50, false), (0, 51, true)]),
    feature("MIX_Y0.INIT", 8, &[(0, 55, true), (5, 56, true)]),
    feature("MIX_Y0.L0", 1, &[(0, 57, true)]),
    feature("MIX_Y0.L1", 1, &[(0, 58, true)]),
    feature("MIX_Y0.BYPASS", 1, &[(0, 59, true)]),
    feature("PAD_Y0.FAST", 1, &[(0, 60, true)]),
    feature("PAD_Y0.SLOW", 1, &[(0, 61, true)]),
    feature("PAD_Y0.KEEPER", 1, &[(0, 62, true)]),
    feature("STRAP_OUT.STRAP", 1, &[(0, 63, true)]),
    feature("LUT_IN2.VCC", 1, &[(0, 64, true)]),
    feature("LUT_IN2.GND", 1, &[(0, 65, true)]),
];

fn chip_data(version: FormatVersion) -> Vec<u8> {
    let wire = |name| position(WIRES.iter().copied(), name);
    let (half, int) = (0, 1);
    let joined = |places: [(usize, &'static str); 2]| {
        let place = |(tile, name)| FabricWire {
            tile,
            wire: wire(name),
        };
        places.map(place).to_vec()
    };
    Fabric {
        known_ids: vec![],
        tile_types: vec![chip_tile_type("INT", WIRES, PIPS)],
        grid: vec![vec![0], vec![0]],
        nodes: vec![
            joined([(half, "LONG0"), (int, "LONG1")]),
            joined([(int, "TWIN0"), (int, "TWIN1")]),
            joined([(int, "GND"), (int, "STRAP")]),
        ],
    }
    .to_bytes(version)
}

fn int() -> TileType {
    let tie_off = |name, wire, constant| PinRow {
        constant: Some(constant),
        ..pin(name, wire, Output)
    };
    let names = Names {
        wires: WIRES,
        features: INT_FEATURES,
    };
    let clock_buffer = Site {
        settings: vec![names.options(
            "CE",
            &[
                ("USED", &["BUFHCE.BUFHCE_X1Y1.IN_USE"]),
                (
                    "ALWAYS",
                    &["BUFHCE.BUFHCE_X1Y1.IN_USE", "BUFHCE.BUFHCE_X1Y1.ZINV_CE"],
                ),
            ],
        )],
        ..names.site(
            "BUFHCE",
            "BUFHCE.BUFHCE_X1Y1",
            &[pin("I", "CLK_IN", Input), pin("O", "CLK_OUT", Output)],
        )
    };
    let flip_flop_slice = Site {
        settings: vec![
            names.options("AFF.ZINI", &[("ON", &["SLICEL_X0.AFF.ZINI"]), ("OFF", &[])]),
            names.options(
                "AFFMUX",
                &[
                    ("NONE", &[]),
                    ("O6", &["SLICEL_X0.AFFMUX.O6"]),
                    ("O5", &["SLICEL_X0.AFFMUX.O5"]),
                ],
            ),
        ],
        ..names.site("SLICEL", "SLICEL_X0", &[pin("AQ", "A", Output)])
    };
    let lut_slice = Site {
        luts: vec![names.lut(
            "ALUT",
            "SLICEL_X1.ALUT.INIT",
            &[
                ("O6", &["A1", "A2"], 0),
                ("O5", &["A1"], 0),
                ("HIGH", &["A1"], 2),
            ],
        )],
        settings: vec![names.word("ALUT.INIT", "SLICEL_X1.ALUT.INIT")],
        ..names.site(
            "SLICEL",
            "SLICEL_X1",
            &[
                pin("AX", "C", Input),
                pin("A1", "LUT_IN", Input),
                pin("A2", "LUT_IN2", Input),
                pin("A", "LUT_OUT", Output),
            ],
        )
    };
    TileType {
        chip_type: 0,
        pips: fasm_pips(PIPS, INT_FEATURES),
        sites: vec![
            site(
                "TIEOFF",
                names.pins(&[
                    tie_off("HARD0", "GND", Constant::Gnd),
                    tie_off("HARD1", "VCC", Constant::Vcc),
                ]),
            ),
            clock_buffer,
            flip_flop_slice,
            lut_slice,
            names.mix("MIX_Y0"),
            names.pad("PAD_Y0"),
        ],
        features: fasm_features(INT_FEATURES),
    }
}

fn half() -> TileType {
    TileType {
        chip_type: 0,
        pips: undocumented_pips(PIPS),
        sites: vec![],
        features: fasm_features(&[FF_ZINI]),
    }
}

/// Two tiles of one chip tile type. `HALF_X0Y1` has almost none of the features of
/// `INT_X0Y0`, so it has a FASM tile type of its own.
pub fn file(version: FormatVersion) -> Vec<u8> {
    let section = FasmSection {
        known_ids: vec![],
        parts: texts(&["part-1"]),
        tiles: vec![
            Tile {
                name: "HALF_X0Y1".to_owned(),
                tile_type: 1,
                sites: vec![],
            },
            Tile {
                name: "INT_X0Y0".to_owned(),
                tile_type: 0,
                sites: texts(&[
                    "TIEOFF_X0Y0",
                    "BUFHCE_X1Y13",
                    "SLICE_X2Y0",
                    "SLICE_X3Y0",
                    "MIX_X0Y0",
                    "PAD_X0Y0",
                ]),
            },
        ],
        tile_types: vec![int(), half()],
    };
    with_fasm_section(&chip_data(version), &section).expect("the names fit the chip data")
}

/// Six tiles in a column, the inner ones with the names of `INT_X0Y0`.
pub fn grid(version: FormatVersion) -> Vec<u8> {
    let sites = |tile: usize| {
        [
            "TIEOFF_X0",
            "BUFHCE_X1",
            "SLICE_X2",
            "SLICE_X3",
            "MIX_X0",
            "PAD_X0",
        ]
        .map(|site| format!("{site}Y{tile}"))
        .to_vec()
    };
    let first = [
        "KNOB_X0Y0",
        "KNOB_X1Y0",
        "KNOB_X2Y0",
        "KNOB_X3Y0",
        "MIX_X0Y0",
    ];
    let knobs = (0..5).map(|x| format!("KNOB_X{x}Y5")).collect();
    Grid {
        is_row: false,
        part: "part-1",
        wires: WIRES,
        pips: PIPS,
        inner: int(),
        twins: &[["TWIN0", "TWIN1"], ["GND", "STRAP"]],
        tile_names: [
            "EDGE_X0Y0",
            "INT_X0Y1",
            "INT_X0Y2",
            "INT_X0Y3",
            "INT_X0Y4",
            "ODD_X0Y5",
        ],
        sites: [texts(&first), sites(1), sites(2), sites(3), sites(4), knobs],
    }
    .file(version)
}
