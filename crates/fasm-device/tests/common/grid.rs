use super::{PipRow, chip_tile_type, fasm_pips, pip, position, site, texts, unnamed};
use himbaechel_chipdb::chipdb::FormatVersion;
use himbaechel_chipdb::chipdb::fabric::{Fabric, FabricWire};
use himbaechel_chipdb::fasm_section::PipKind::Undocumented;
use himbaechel_chipdb::fasm_section::{FasmSection, Tile, TileType, with_fasm_section};

/// The number of equal tiles between the two ends.
const INNER: usize = 4;

/// The wire that the last tile does not have.
const MISSING_WIRE: &str = "TAP";

/// A line of six tiles. The first has the wires of the next four, and a `MIX` without pins as
/// its last site. The next four are of the type `inner`. The last lacks a wire, has another
/// site in the place of `MIX`, and none in the place of `PAD`.
///
/// `MEET` of an inner tile is on one node with `MIX_I0` of the next one, and `TAP_OUT` of the
/// first inner tile is on one node with `MIX_I1` of the others.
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
        let wire = |tile, name| FabricWire {
            tile,
            wire: position(self.wires.iter().copied(), name),
        };
        let inner = 1..=INNER;
        let twins = inner.clone().flat_map(|tile| {
            let node = move |names: &[&'static str; 2]| names.map(|name| wire(tile, name)).to_vec();
            self.twins.iter().map(node)
        });
        let next = (1..INNER).map(|tile| vec![wire(tile, "MEET"), wire(tile + 1, "MIX_I0")]);
        let wide = inner.map(|tile| wire(tile, if tile == 1 { "TAP_OUT" } else { "MIX_I1" }));
        let nodes = twins.chain(next).chain([wide.collect()]).collect();

        let last_wires: Vec<_> = { self.wires.iter().copied() }
            .filter(|&name| name != MISSING_WIRE)
            .collect();
        let last_pips: Vec<_> = { self.pips.iter().copied() }
            .filter(|pip| pip.source != MISSING_WIRE && pip.destination != MISSING_WIRE)
            .collect();
        let chip_types = [0, 0, 0, 0, 0, 1];
        let chip_data = Fabric {
            known_ids: vec![],
            tile_types: vec![
                chip_tile_type("INNER", self.wires, self.pips),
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
                undocumented(0, self.pips, &first_sites),
                self.inner,
                undocumented(1, &last_pips, &last_sites),
            ],
        };
        with_fasm_section(&chip_data, &section).expect("the names fit the chip data")
    }
}
