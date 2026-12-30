//! A column of tiles whose BELs have dedicated connections beside the general routing: a
//! carry chain from tile to tile, and a LUT in front of the carry and of the flip-flop.

use super::{position, texts};
use himbaechel_chipdb::chipdb::FormatVersion;
use himbaechel_chipdb::chipdb::fabric::{
    Fabric, FabricBel, FabricBelPin, FabricPip, FabricTileType, FabricWire,
};
use himbaechel_chipdb::netlist::PortType;

/// The number of tiles of the column.
pub const TILES: usize = 12;

/// The wires of the general routing in a tile. One leads to the next, and the last one to the
/// tile below, so that a pin on it has all of them behind it.
const ROUTING: usize = 32;

/// The name of a pin, its wire and its direction.
type PinRow = (&'static str, &'static str, PortType);

/// The name of each BEL, its type and its pins.
const BELS: &[(&str, &str, &[PinRow])] = &[
    (
        "LUT",
        "LUT",
        &[
            ("I0", "LUT_I0", PortType::In),
            ("O", "LUT_O", PortType::Out),
        ],
    ),
    (
        "CHAIN",
        "CHAIN",
        &[
            ("CI", "CI", PortType::In),
            ("S", "S", PortType::In),
            ("CO", "CO", PortType::Out),
        ],
    ),
    (
        "FF0",
        "FF",
        &[
            ("D", "D0", PortType::In),
            ("C", "C", PortType::In),
            ("Q", "Q0", PortType::Out),
        ],
    ),
    (
        "FF1",
        "FF",
        &[
            ("D", "D1", PortType::In),
            ("C", "C", PortType::In),
            ("Q", "Q1", PortType::Out),
        ],
    ),
    ("PAD_VARIANT", "PAD", &[("P", "P", PortType::InOut)]),
    ("PAD", "PAD", &[("P", "P", PortType::InOut)]),
    ("BUFFER", "BUFFER", &[("O", "P", PortType::Out)]),
];

const WIRES: &[&str] = &[
    "LUT_I0", "LUT_O", "CI", "S", "CO", "D0", "D1", "C", "Q0", "Q1", "P",
];

/// A wire of a site and the ones that drive it.
const SITE_PIPS: &[(&str, &[&str])] = &[("S", &["LUT_O"]), ("D0", &["LUT_O"])];
const FROM_ROUTING: &[&str] = &["LUT_I0", "D0", "D1", "C"];
const TO_ROUTING: &[&str] = &["LUT_O", "Q0", "Q1"];

/// The last tile differs from the others: the general routing reaches the pin `S` in it.
pub fn file(version: FormatVersion) -> Vec<u8> {
    let routing: Vec<String> = (0..ROUTING).map(|index| format!("R{index}")).collect();
    let wires = [texts(WIRES), routing].concat();
    let wire = |name: &str| position(wires.iter().map(String::as_str), name);
    let pip = |source: &str, destination: &str| FabricPip {
        source: wire(source),
        destination: wire(destination),
    };
    let last = format!("R{}", ROUTING - 1);
    let steps = (1..ROUTING).map(|to| pip(&format!("R{}", to - 1), &format!("R{to}")));
    let inside = SITE_PIPS.iter();
    let inside = inside.flat_map(|&(to, sources)| sources.iter().map(move |&from| pip(from, to)));
    let into = FROM_ROUTING.iter().map(|to| pip(&last, to));
    let out = TO_ROUTING.iter().map(|from| pip(from, "R0"));
    let pips: Vec<FabricPip> = steps.chain(inside).chain(into).chain(out).collect();
    let bel = |&(name, bel_type, pins): &(&str, &str, &[PinRow])| FabricBel {
        name: name.to_owned(),
        bel_type: bel_type.to_owned(),
        pins: pins
            .iter()
            .map(|&(name, on, direction)| FabricBelPin {
                name: name.to_owned(),
                wire: wire(on),
                direction,
            })
            .collect(),
        ..FabricBel::default()
    };
    let tile_type = |name: &str, pips: Vec<FabricPip>| FabricTileType {
        name: name.to_owned(),
        wires: wires.clone(),
        pips,
        bels: BELS.iter().map(bel).collect(),
    };
    let last_tile = [pips.clone(), vec![pip(&last, "S")]].concat();
    let below = |tile: usize, from: &str, to: &str| {
        let ends = [(tile, from), (tile + 1, to)];
        ends.map(|(tile, name)| FabricWire {
            tile,
            wire: wire(name),
        })
        .to_vec()
    };
    let nodes = (0..TILES - 1).flat_map(|tile| [below(tile, "CO", "CI"), below(tile, &last, "R0")]);
    Fabric {
        known_ids: vec![],
        tile_types: vec![tile_type("TILE", pips), tile_type("BOTTOM", last_tile)],
        grid: (0..TILES)
            .map(|tile| vec![usize::from(tile == TILES - 1)])
            .collect(),
        nodes: nodes.collect(),
    }
    .to_bytes(version)
}
