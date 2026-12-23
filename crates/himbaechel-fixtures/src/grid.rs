use super::{PipRow, chip_tile_type, fasm_pips, pip, position, site, texts, unnamed};
use himbaechel_chipdb::chipdb::FormatVersion;
use himbaechel_chipdb::chipdb::fabric::{Fabric, FabricWire};
use himbaechel_chipdb::fasm_section::PipKind::{Programmable, Undocumented};
use himbaechel_chipdb::fasm_section::{
    Bit, FasmSection, Feature, Pip, Tile, TileType, with_fasm_section,
};

/// The number of equal tiles between the two ends.
const INNER: usize = 4;

/// The wire that the last tile does not have.
const MISSING_WIRE: &str = "TAP";

/// The bit of `CLOCK = RISING` in both fabrics.
const RISING_BIT: u32 = 53;

/// The lanes from `PAD_OUT` to `MAZE`. Each takes the wire that the same lane of the next tile
/// starts with.
const LANES: [[&str; 2]; 10] = [
    ["LANE0", "LANE_END0"],
    ["LANE1", "LANE_END1"],
    ["LANE2", "LANE_END2"],
    ["LANE3", "LANE_END3"],
    ["LANE4", "LANE_END4"],
    ["LANE5", "LANE_END5"],
    ["LANE6", "LANE_END6"],
    ["LANE7", "LANE_END7"],
    ["LANE8", "LANE_END8"],
    ["LANE9", "LANE_END9"],
];

/// A wire and the ones that drive it.
const MESH: &[(&str, &[&str])] = &[
    ("RAIL", &["TWIN0"]),
    ("RAIL_END", &["RAIL"]),
    ("EAST", &["TWIN0", "WEST"]),
    ("SIDE", &["TWIN0"]),
    ("SIDE_END", &["SIDE"]),
    ("FAR", &["SIDE_END"]),
    ("GOAL", &["RAIL", "WEST", "FAR_END"]),
];

/// The PIPs that only a grid has, from a pad to the `GOAL` and the `MAZE` of another tile.
fn mesh_pips() -> Vec<PipRow> {
    let mesh = MESH.iter().flat_map(|&(destination, sources)| {
        sources.iter().map(move |&source| (source, destination))
    });
    let lanes = LANES
        .iter()
        .flat_map(|&[lane, end]| [("TWIN0", lane), (end, lane), (end, "MAZE")]);
    mesh.chain(lanes)
        .map(|(source, destination)| pip(source, destination, unnamed(Programmable)))
        .collect()
}

/// A line of six tiles. The first has the wires of the next four, and a `MIX` without pins as
/// its last site. The next four are of the type `inner`. The last lacks a wire, has another
/// site in the place of `MIX`, and none in the place of `PAD`.
///
/// `MEET` of an inner tile is on one node with `MIX_I0` of the next one, and `TAP_OUT` of the
/// first inner tile is on one node with `MIX_I1` of the others. `RAIL` is one node in all of
/// them, `EAST` leads to `WEST` of the next one, and `FAR` leads to `FAR_END` two tiles on.
pub(super) struct Grid<'n> {
    pub(super) is_row: bool,
    pub(super) part: &'n str,
    pub(super) wires: &'n [&'static str],
    pub(super) pips: &'n [PipRow],
    pub(super) inner: TileType,
    /// The wires of an inner tile that are on one node.
    pub(super) twins: &'n [[&'static str; 2]],
    pub(super) tile_names: [&'n str; INNER + 2],
    /// The names of the sites of each tile.
    pub(super) sites: [Vec<String>; INNER + 2],
}

impl Grid<'_> {
    pub(super) fn file(self, version: FormatVersion) -> Vec<u8> {
        let mesh_wires = [
            "RAIL", "RAIL_END", "EAST", "WEST", "SIDE", "SIDE_END", "FAR", "FAR_END", "GOAL",
        ];
        let wires = [self.wires, &mesh_wires, LANES.as_flattened(), &["MAZE"]].concat();
        let mesh = mesh_pips();
        let pips = [self.pips, &mesh].concat();
        let wire = |tile, name| FabricWire {
            tile,
            wire: position(wires.iter().copied(), name),
        };
        let inner = 1..=INNER;
        let twins = inner.clone().flat_map(|tile| {
            let node = move |names: &[&'static str; 2]| names.map(|name| wire(tile, name)).to_vec();
            self.twins.iter().map(node)
        });
        let next = (1..INNER).map(|tile| vec![wire(tile, "MEET"), wire(tile + 1, "MIX_I0")]);
        let wide = inner.map(|tile| wire(tile, if tile == 1 { "TAP_OUT" } else { "MIX_I1" }));
        let rail = (1..=INNER).map(|tile| wire(tile, "RAIL"));
        let steps = LANES.iter().chain(&[["EAST", "WEST"]]);
        let steps = steps.flat_map(|&[from, to]| {
            (1..INNER).map(move |tile| vec![wire(tile, from), wire(tile + 1, to)])
        });
        let far = (1..INNER - 1).map(|tile| vec![wire(tile, "FAR"), wire(tile + 2, "FAR_END")]);
        let nodes = (twins.chain(next).chain([wide.collect(), rail.collect()]))
            .chain(steps)
            .chain(far)
            .collect();

        let last_wires: Vec<_> = { wires.iter().copied() }
            .filter(|&name| name != MISSING_WIRE)
            .collect();
        let last_pips: Vec<_> = { pips.iter().copied() }
            .filter(|pip| pip.source != MISSING_WIRE && pip.destination != MISSING_WIRE)
            .collect();
        let chip_types = [0, 0, 0, 0, 0, 1];
        let chip_data = Fabric {
            known_ids: vec![],
            tile_types: vec![
                chip_tile_type("INNER", &wires, &pips),
                chip_tile_type("LAST", &last_wires, &last_pips),
            ],
            grid: match self.is_row {
                true => vec![chip_types.to_vec()],
                false => chip_types.map(|chip_type| vec![chip_type]).to_vec(),
            },
            nodes,
        }
        .to_bytes(version);

        let undocumented = |chip_type, pips: &[PipRow], site_types: &[&str]| {
            let pips = pips
                .iter()
                .map(|row| pip(row.source, row.destination, unnamed(Undocumented)));
            TileType {
                chip_type,
                pips: fasm_pips(&pips.collect::<Vec<_>>(), &[]),
                sites: (site_types.iter())
                    .map(|site_type| site(site_type, None, &[], &[]))
                    .collect(),
                features: vec![],
            }
        };
        let mut first_sites = vec!["KNOB"; self.sites[0].len()];
        *first_sites.last_mut().unwrap() = "MIX";
        let last_sites = vec!["KNOB"; self.sites[INNER + 1].len()];
        let tiles = std::iter::zip(self.tile_names, self.sites)
            .zip([0, 1, 1, 1, 1, 2])
            .map(|((name, sites), tile_type)| Tile {
                name: name.to_owned(),
                tile_type,
                sites,
            });
        let section = FasmSection {
            known_ids: vec![],
            parts: texts(&[self.part]),
            tiles: tiles.collect(),
            tile_types: vec![
                undocumented(0, &pips, &first_sites),
                with_mesh(self.inner, &mesh),
                undocumented(1, &last_pips, &last_sites),
            ],
        };
        with_fasm_section(&chip_data, &section).expect("the names fit the chip data")
    }
}

/// `tile_type` with the PIPs of `mesh`, each with a feature and a bit of its own. The one to
/// `SIDE` disagrees with a rising clock.
fn with_mesh(mut tile_type: TileType, mesh: &[PipRow]) -> TileType {
    let bit = |number, value| Bit {
        address: 0,
        number,
        value,
    };
    for (row, number) in mesh.iter().zip(100..) {
        let (source, destination) = (row.source, row.destination);
        tile_type.pips.push(Some(Pip {
            kind: Programmable,
            elsewhere: false,
            through: None,
            feature: Some(tile_type.features.len() as u32),
            needs: vec![],
        }));
        tile_type.features.push(Feature {
            name: format!("{destination}.{source}"),
            width: 1,
            bits: vec![bit(number, true)]
                .into_iter()
                .chain((destination == "SIDE").then(|| bit(RISING_BIT, false)))
                .collect(),
        });
    }
    tile_type
}
