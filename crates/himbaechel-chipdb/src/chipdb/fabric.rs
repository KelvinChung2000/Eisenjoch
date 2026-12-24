//! Chip data of any shape for tests (`feature = "test-utils"`).

use std::mem::offset_of;

use indexmap::{IndexMap, IndexSet};
use zerocopy::{FromZeros, IntoBytes};

use super::pod::{
    BelDataPod, BelPinPod, BelPinRefPod, ChipInfoPod, ChipInfoTailPod, ConstIdDataPod,
    NodeRefChunkPod, NodeShapePod, PipDataPod, RelNodeRefPod, RelTileWireRefPod, TileInstPod,
    TileRoutingShapePod, TileTypePod, TileWireDataPod,
};
use super::relptr::{RelPtr, RelSlice};
use super::relwriter::{positions, RelRangeError, RelWriter};
use super::{FormatVersion, CHIPDB_MAGIC};
use crate::netlist::PortType;

const TILE_WIRE: RelNodeRefPod = RelNodeRefPod {
    dx_mode: RelNodeRefPod::MODE_TILE_WIRE,
    dy: 0,
    wire: 0,
};

/// Tiles are numbered row by row, so tile `y * width + x` has the tile type `grid[y][x]`.
/// `known_ids` are constids that the chip data only counts, as a generator compiles them in.
#[derive(Debug, Clone, Default)]
pub struct Fabric {
    pub known_ids: Vec<String>,
    pub tile_types: Vec<FabricTileType>,
    pub grid: Vec<Vec<usize>>,
    pub nodes: Vec<Vec<FabricWire>>,
}

#[derive(Debug, Clone, Default)]
pub struct FabricTileType {
    pub name: String,
    pub wires: Vec<String>,
    pub pips: Vec<FabricPip>,
    pub bels: Vec<FabricBel>,
}

#[derive(Debug, Clone, Copy)]
pub struct FabricPip {
    pub source: usize,
    pub destination: usize,
}

#[derive(Debug, Clone)]
pub struct FabricBel {
    pub name: String,
    pub bel_type: String,
    pub pins: Vec<FabricBelPin>,
}

#[derive(Debug, Clone)]
pub struct FabricBelPin {
    pub name: String,
    pub wire: usize,
    pub direction: PortType,
}

/// A member of a node. The first member of a node is its canonical wire.
#[derive(Debug, Clone, Copy)]
pub struct FabricWire {
    pub tile: usize,
    pub wire: usize,
}

impl Fabric {
    /// Panics when the chip data format cannot hold the fabric.
    pub fn to_bytes(&self, version: FormatVersion) -> Vec<u8> {
        self.write(version)
            .expect("the chip data of a test fabric is below 2 GiB")
    }

    fn write(&self, version: FormatVersion) -> Result<Vec<u8>, RelRangeError> {
        let mut out = RelWriter::new(Vec::new());
        let mut ids: IndexSet<&str> = IndexSet::from([""]);
        ids.extend(self.known_ids.iter().map(String::as_str));

        let (chip, tail) = write_root(
            &mut out,
            version,
            [int(self.width()), int(self.grid.len())],
            ["test", "test-fabric", "fasm-toolkit"],
        )?;
        self.write_tile_types(&mut out, &mut ids, chip)?;
        self.write_tiles(&mut out, &mut ids, chip)?;
        self.write_nodes(&mut out, version, chip)?;
        let known = match self.known_ids.len() {
            0 => 0,
            named => named + 1,
        };
        write_ids(&mut out, &ids, known, tail)?;
        Ok(out.into_bytes())
    }

    fn write_tile_types<'a>(
        &'a self,
        out: &mut RelWriter,
        ids: &mut IndexSet<&'a str>,
        chip: usize,
    ) -> Result<(), RelRangeError> {
        let records: Vec<_> = self
            .tile_types
            .iter()
            .map(|tile_type| TileTypePod {
                type_name: intern(ids, &tile_type.name),
                ..TileTypePod::new_zeroed()
            })
            .collect();
        let start = out.link(chip + offset_of!(ChipInfoPod, tile_types), &records)?;
        for (at, tile_type) in positions::<TileTypePod>(start).zip(&self.tile_types) {
            tile_type.write(out, ids, at)?;
        }
        Ok(())
    }

    fn write_tiles<'a>(
        &'a self,
        out: &mut RelWriter,
        ids: &mut IndexSet<&'a str>,
        chip: usize,
    ) -> Result<(), RelRangeError> {
        let records: Vec<_> = self
            .grid
            .iter()
            .flatten()
            .enumerate()
            .map(|(tile, &tile_type)| TileInstPod {
                name_prefix: intern(ids, &self.tile_types[tile_type].name),
                tile_type: int(tile_type),
                shape: int(tile),
                extra_data: RelPtr::NULL,
            })
            .collect();
        out.link(chip + offset_of!(ChipInfoPod, tile_insts), &records)?;
        Ok(())
    }

    fn write_nodes(
        &self,
        out: &mut RelWriter,
        version: FormatVersion,
        chip: usize,
    ) -> Result<(), RelRangeError> {
        let mut tiles: Vec<Vec<RelNodeRefPod>> = self
            .grid
            .iter()
            .flatten()
            .map(|&tile_type| vec![TILE_WIRE; self.tile_types[tile_type].wires.len()])
            .collect();
        for (index, node) in self.nodes.iter().enumerate() {
            let root = node[0];
            for &member in node {
                let (dx, dy) = self.distance(member, root);
                tiles[member.tile][member.wire] = RelNodeRefPod {
                    dx_mode: dx,
                    dy,
                    wire: root.wire.try_into().expect("a wire index fits 16 bits"),
                };
            }
            tiles[root.tile][root.wire] = RelNodeRefPod {
                dx_mode: RelNodeRefPod::MODE_IS_ROOT,
                dy: i16::try_from(index).expect("a test fabric has at most 32767 nodes"),
                wire: 0,
            };
        }

        let shapes = vec![TileRoutingShapePod::new_zeroed(); tiles.len()];
        let start = out.link(chip + offset_of!(ChipInfoPod, tile_shapes), &shapes)?;
        let fields = positions::<TileRoutingShapePod>(start)
            .map(|at| at + offset_of!(TileRoutingShapePod, wire_to_node));
        match version {
            FormatVersion::V6 | FormatVersion::V7 => {
                for (field, wires) in fields.zip(&tiles) {
                    out.link(field, wires)?;
                }
            }
            FormatVersion::V9 => write_chunks(out, fields.zip(&tiles))?,
        }

        let shapes = vec![
            NodeShapePod {
                tile_wires: RelSlice::EMPTY,
                timing_idx: -1,
            };
            self.nodes.len()
        ];
        let start = out.link(chip + offset_of!(ChipInfoPod, node_shapes), &shapes)?;
        for (at, node) in positions::<NodeShapePod>(start).zip(&self.nodes) {
            let members: Vec<_> = node
                .iter()
                .map(|&member| {
                    let (dx, dy) = self.distance(node[0], member);
                    RelTileWireRefPod {
                        dx,
                        dy,
                        wire: member.wire.try_into().expect("a wire index fits 15 bits"),
                    }
                })
                .collect();
            out.link(at + offset_of!(NodeShapePod, tile_wires), &members)?;
        }
        Ok(())
    }

    fn width(&self) -> usize {
        self.grid.first().map_or(0, Vec::len)
    }

    fn distance(&self, from: FabricWire, to: FabricWire) -> (i16, i16) {
        let delta = |from: usize, to: usize| {
            i16::try_from(to as i64 - from as i64).expect("a tile distance fits 16 bits")
        };
        let width = self.width();
        (
            delta(from.tile % width, to.tile % width),
            delta(from.tile / width, to.tile / width),
        )
    }
}

impl FabricTileType {
    fn write<'a>(
        &'a self,
        out: &mut RelWriter,
        ids: &mut IndexSet<&'a str>,
        at: usize,
    ) -> Result<(), RelRangeError> {
        let bels: Vec<_> = self
            .bels
            .iter()
            .enumerate()
            .map(|(z, bel)| BelDataPod {
                name: intern(ids, &bel.name),
                bel_type: intern(ids, &bel.bel_type),
                z: z.try_into().expect("a BEL index fits 15 bits"),
                ..BelDataPod::new_zeroed()
            })
            .collect();
        let start = out.link(at + offset_of!(TileTypePod, bels), &bels)?;
        for (at, bel) in positions::<BelDataPod>(start).zip(&self.bels) {
            let pins: Vec<_> = bel
                .pins
                .iter()
                .map(|pin| BelPinPod {
                    name: intern(ids, &pin.name),
                    wire: int(pin.wire),
                    dir: pin.direction as i32,
                })
                .collect();
            out.link(at + offset_of!(BelDataPod, pins), &pins)?;
        }

        let pips: Vec<_> = self
            .pips
            .iter()
            .map(|pip| PipDataPod {
                src_wire: int(pip.source),
                dst_wire: int(pip.destination),
                timing_idx: -1,
                ..PipDataPod::new_zeroed()
            })
            .collect();
        out.link(at + offset_of!(TileTypePod, pips), &pips)?;

        let wires: Vec<_> = self
            .wires
            .iter()
            .enumerate()
            .map(|(index, name)| TileWireDataPod {
                name: intern(ids, name),
                tile_wire: int(index),
                timing_idx: -1,
                ..TileWireDataPod::new_zeroed()
            })
            .collect();
        let start = out.link(at + offset_of!(TileTypePod, wires), &wires)?;
        for (wire, at) in positions::<TileWireDataPod>(start)
            .take(wires.len())
            .enumerate()
        {
            let uphill = self.pips_where(|pip| pip.destination == wire);
            out.link(at + offset_of!(TileWireDataPod, pips_uphill), &uphill)?;
            let downhill = self.pips_where(|pip| pip.source == wire);
            out.link(at + offset_of!(TileWireDataPod, pips_downhill), &downhill)?;
            let bel_pins: Vec<_> = self
                .bels
                .iter()
                .enumerate()
                .flat_map(|(bel, spec)| spec.pins.iter().map(move |pin| (bel, pin)))
                .filter(|(_, pin)| pin.wire == wire)
                .map(|(bel, pin)| BelPinRefPod {
                    bel: int(bel),
                    pin: intern(ids, &pin.name),
                })
                .collect();
            out.link(at + offset_of!(TileWireDataPod, bel_pins), &bel_pins)?;
        }
        Ok(())
    }

    fn pips_where(&self, wanted: impl Fn(&FabricPip) -> bool) -> Vec<i32> {
        (0..)
            .zip(&self.pips)
            .filter_map(|(index, pip)| wanted(pip).then_some(index))
            .collect()
    }
}

/// Writes the root structure and gives the positions of its two parts. `texts` are the names of
/// the micro-architecture, the chip and the generator.
pub(super) fn write_root(
    out: &mut RelWriter,
    version: FormatVersion,
    [width, height]: [i32; 2],
    texts: [&str; 3],
) -> Result<(usize, usize), RelRangeError> {
    let root = out.push(&[0i32]);
    let chip = out.push(&[ChipInfoPod {
        magic: CHIPDB_MAGIC,
        version: version as i32,
        width,
        height,
        ..ChipInfoPod::new_zeroed()
    }]);
    out.push(&vec![0u8; version.part_numbers_size()]);
    let tail = out.push(&[ChipInfoTailPod::new_zeroed()]);
    out.point(root, chip)?;
    let fields = [
        offset_of!(ChipInfoPod, uarch),
        offset_of!(ChipInfoPod, name),
        offset_of!(ChipInfoPod, generator),
    ];
    for (field, text) in fields.into_iter().zip(texts) {
        write_text(out, chip + field, text)?;
    }
    Ok((chip, tail))
}

/// Writes the constids after the first `known`, which the database only counts.
pub(super) fn write_ids(
    out: &mut RelWriter,
    ids: &IndexSet<&str>,
    known: usize,
    tail: usize,
) -> Result<(), RelRangeError> {
    let data = out.push(&[ConstIdDataPod {
        known_id_count: int(known),
        bba_ids: RelSlice::EMPTY,
    }]);
    out.point(tail + offset_of!(ChipInfoTailPod, extra_constids), data)?;
    let pointers = vec![RelPtr::<u8>::NULL; ids.len() - known];
    let start = out.link(data + offset_of!(ConstIdDataPod, bba_ids), &pointers)?;
    for (at, text) in positions::<RelPtr<u8>>(start).zip(ids.iter().skip(known)) {
        write_text(out, at, text)?;
    }
    Ok(())
}

/// Like nextpnr's generator, shares equal chunks and ends a shape at its last wire in a node.
fn write_chunks<'t>(
    out: &mut RelWriter,
    shapes: impl Iterator<Item = (usize, &'t Vec<RelNodeRefPod>)>,
) -> Result<(), RelRangeError> {
    let in_node = |node_ref: &RelNodeRefPod| node_ref.dx_mode != TILE_WIRE.dx_mode;
    let mut written = IndexMap::new();
    for (field, wires) in shapes {
        let used = wires.iter().rposition(in_node).map_or(0, |last| last + 1);
        let chunks: Vec<_> = wires[..used]
            .chunks(NodeRefChunkPod::WIRES)
            .map(|wires| {
                let mut refs = [TILE_WIRE; NodeRefChunkPod::WIRES];
                refs[..wires.len()].copy_from_slice(wires);
                *written
                    .entry(refs.as_bytes().to_vec())
                    .or_insert_with(|| out.push(&refs))
            })
            .collect();
        let start = out.link(field, &vec![RelPtr::<NodeRefChunkPod>::NULL; chunks.len()])?;
        for (pointer, chunk) in positions::<RelPtr<NodeRefChunkPod>>(start).zip(chunks) {
            out.point(pointer, chunk)?;
        }
    }
    Ok(())
}

pub(super) fn int(value: usize) -> i32 {
    value
        .try_into()
        .expect("a count or index of a test fabric fits 31 bits")
}

pub(super) fn intern<'a>(ids: &mut IndexSet<&'a str>, name: &'a str) -> i32 {
    int(ids.insert_full(name).0)
}

fn write_text(out: &mut RelWriter, field: usize, text: &str) -> Result<(), RelRangeError> {
    let start = out.push(&[text.as_bytes(), &[0]].concat());
    out.point(field, start)
}
