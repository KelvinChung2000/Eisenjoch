//! Chip data of any shape for tests (`feature = "test-utils"`).

use std::mem::{offset_of, take};

use indexmap::IndexMap;
use zerocopy::{FromZeros, IntoBytes};

use super::pod::{
    BelDataPod, BelPinPod, BelPinRefPod, ChipInfoPod, ChipInfoTailPod, ConstIdDataPod,
    NodeRefChunkPod, NodeShapePod, PipDataPod, RelNodeRefPod, RelTileWireRefPod, TileInstPod,
    TileRoutingShapePod, TileTypePod, TileWireDataPod,
};
use super::relptr::{RelPtr, RelSlice};
use super::relwriter::{positions, RelRangeError, RelWriter};
use super::xilinx::{XilinxSitePod, XilinxTilePod};
use super::{FormatVersion, SiteKey, CHIPDB_MAGIC, XILINX_UARCH};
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

#[derive(Debug, Clone, Default)]
pub struct FabricBel {
    pub name: String,
    pub bel_type: String,
    pub pins: Vec<FabricBelPin>,
    /// Such as [`BelDataPod::FLAG_PKGPIN`].
    pub flags: u32,
    /// Only a [`XilinxFabric`] gives it a meaning.
    pub site: SiteKey,
}

/// A fabric of nextpnr's `xilinx` architecture, with the sites that its tiles name.
#[derive(Debug, Clone, Default)]
pub struct XilinxFabric {
    pub fabric: Fabric,
    pub sites: Vec<FabricSite>,
}

/// The name of a site is `prefix` with the coordinates `xy`. In its tile, the names of its BELs
/// and wires start with `prefix` and the coordinates `xy_in_tile`.
#[derive(Debug, Clone)]
pub struct FabricSite {
    pub tile: usize,
    pub prefix: String,
    pub xy: [i16; 2],
    pub xy_in_tile: [i16; 2],
}

impl XilinxFabric {
    /// Panics when the chip data format cannot hold the fabric.
    pub fn to_bytes(&self, version: FormatVersion) -> Vec<u8> {
        self.fabric
            .write(version, XILINX_UARCH, &self.sites)
            .expect("the chip data of a test fabric is below 2 GiB")
    }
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
        self.to_bytes_of(version, "test")
    }

    /// The bytes of a chip database whose micro-architecture is `uarch`. Panics as
    /// [`to_bytes`](Self::to_bytes) does.
    pub fn to_bytes_of(&self, version: FormatVersion, uarch: &str) -> Vec<u8> {
        self.write(version, uarch, &[])
            .expect("the chip data of a test fabric is below 2 GiB")
    }

    fn write<'a>(
        &'a self,
        version: FormatVersion,
        uarch: &str,
        sites: &'a [FabricSite],
    ) -> Result<Vec<u8>, RelRangeError> {
        let mut out = RelWriter::new(Vec::new());
        out.strings.insert("");
        out.strings
            .extend(self.known_ids.iter().map(String::as_str));

        let (chip, tail) = write_root(
            &mut out,
            version,
            [int(self.width()), int(self.grid.len())],
            [uarch, "test-fabric", "fasm-toolkit"],
        )?;
        self.write_tile_types(&mut out, chip)?;
        self.write_tiles(&mut out, chip, sites)?;
        self.write_nodes(&mut out, version, chip)?;
        let known = match self.known_ids.len() {
            0 => 0,
            named => named + 1,
        };
        write_ids(&mut out, known, tail)?;
        Ok(out.into_bytes())
    }

    fn write_tile_types<'a>(
        &'a self,
        out: &mut RelWriter<'a>,
        chip: usize,
    ) -> Result<(), RelRangeError> {
        out.link_records(
            chip + offset_of!(ChipInfoPod, tile_types),
            self.tile_types.iter(),
            |out, tile_type| {
                Ok(TileTypePod {
                    type_name: out.intern(&tile_type.name),
                    ..TileTypePod::new_zeroed()
                })
            },
            |out, at, tile_type| tile_type.write(out, at),
        )
    }

    fn write_tiles<'a>(
        &'a self,
        out: &mut RelWriter<'a>,
        chip: usize,
        sites: &'a [FabricSite],
    ) -> Result<(), RelRangeError> {
        let tiles = self.grid.iter().flatten().enumerate();
        let records = tiles.map(|(tile, &tile_type)| TileInstPod {
            name_prefix: out.intern(&self.tile_types[tile_type].name),
            tile_type: int(tile_type),
            shape: int(tile),
            extra_data: RelPtr::NULL,
        });
        let records: Vec<_> = records.collect();
        let start = out.link(chip + offset_of!(ChipInfoPod, tile_insts), &records)?;
        for (tile, at) in positions::<TileInstPod>(start)
            .take(records.len())
            .enumerate()
        {
            let sites = sites.iter().filter(|site| site.tile == tile);
            let sites: Vec<_> = sites
                .map(|site| XilinxSitePod {
                    name_prefix: out.intern(&site.prefix),
                    xy: site.xy,
                    xy_in_tile: site.xy_in_tile,
                    interconnect_xy: [0; 2],
                    variants: RelSlice::EMPTY,
                })
                .collect();
            if sites.is_empty() {
                continue;
            }
            let record = out.push(&[XilinxTilePod {
                name_prefix: records[tile].name_prefix,
                name_xy: [0; 2],
                sites: RelSlice::EMPTY,
            }]);
            out.point(at + offset_of!(TileInstPod, extra_data), record)?;
            out.link(record + offset_of!(XilinxTilePod, sites), &sites)?;
        }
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
            FormatVersion::V8 | FormatVersion::V9 => write_chunks(out, fields.zip(&tiles))?,
        }

        out.link_records(
            chip + offset_of!(ChipInfoPod, node_shapes),
            self.nodes.iter(),
            |_, _| {
                Ok(NodeShapePod {
                    tile_wires: RelSlice::EMPTY,
                    timing_idx: -1,
                })
            },
            |out, at, node| {
                let members = node.iter().map(|&member| {
                    let (dx, dy) = self.distance(node[0], member);
                    RelTileWireRefPod {
                        dx,
                        dy,
                        wire: member.wire.try_into().expect("a wire index fits 15 bits"),
                    }
                });
                let members: Vec<_> = members.collect();
                out.link(at + offset_of!(NodeShapePod, tile_wires), &members)?;
                Ok(())
            },
        )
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
    fn write<'a>(&'a self, out: &mut RelWriter<'a>, at: usize) -> Result<(), RelRangeError> {
        out.link_records(
            at + offset_of!(TileTypePod, bels),
            self.bels.iter().enumerate(),
            |out, (z, bel)| {
                Ok(BelDataPod {
                    name: out.intern(&bel.name),
                    bel_type: out.intern(&bel.bel_type),
                    z: z.try_into().expect("a BEL index fits 15 bits"),
                    flags: bel.flags,
                    site: bel.site.pack(),
                    ..BelDataPod::new_zeroed()
                })
            },
            |out, at, (_, bel)| {
                let pins = bel.pins.iter().map(|pin| BelPinPod {
                    name: out.intern(&pin.name),
                    wire: int(pin.wire),
                    dir: pin.direction as i32,
                });
                let pins: Vec<_> = pins.collect();
                out.link(at + offset_of!(BelDataPod, pins), &pins)?;
                Ok(())
            },
        )?;

        let pips = self.pips.iter().map(|pip| PipDataPod {
            src_wire: int(pip.source),
            dst_wire: int(pip.destination),
            timing_idx: -1,
            ..PipDataPod::new_zeroed()
        });
        let pips: Vec<_> = pips.collect();
        out.link(at + offset_of!(TileTypePod, pips), &pips)?;

        out.link_records(
            at + offset_of!(TileTypePod, wires),
            self.wires.iter().enumerate(),
            |out, (index, name)| {
                Ok(TileWireDataPod {
                    name: out.intern(name),
                    tile_wire: int(index),
                    timing_idx: -1,
                    ..TileWireDataPod::new_zeroed()
                })
            },
            |out, at, (wire, _)| {
                let uphill = self.pips_where(|pip| pip.destination == wire);
                out.link(at + offset_of!(TileWireDataPod, pips_uphill), &uphill)?;
                let downhill = self.pips_where(|pip| pip.source == wire);
                out.link(at + offset_of!(TileWireDataPod, pips_downhill), &downhill)?;
                let mut bel_pins = Vec::new();
                for (bel, spec) in self.bels.iter().enumerate() {
                    for pin in spec.pins.iter().filter(|pin| pin.wire == wire) {
                        bel_pins.push(BelPinRefPod {
                            bel: int(bel),
                            pin: out.intern(&pin.name),
                        });
                    }
                }
                out.link(at + offset_of!(TileWireDataPod, bel_pins), &bel_pins)?;
                Ok(())
            },
        )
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

impl<'a> RelWriter<'a> {
    pub(super) fn intern(&mut self, name: &'a str) -> i32 {
        int(self.strings.insert_full(name).0)
    }
}

/// Writes the constids after the first `known`, which the database only counts.
pub(super) fn write_ids(
    out: &mut RelWriter,
    known: usize,
    tail: usize,
) -> Result<(), RelRangeError> {
    let data = out.push(&[ConstIdDataPod {
        known_id_count: int(known),
        bba_ids: RelSlice::EMPTY,
    }]);
    out.point(tail + offset_of!(ChipInfoTailPod, extra_constids), data)?;
    let strings = take(&mut out.strings);
    let pointers = vec![RelPtr::<u8>::NULL; strings.len() - known];
    let start = out.link(data + offset_of!(ConstIdDataPod, bba_ids), &pointers)?;
    for (at, text) in positions::<RelPtr<u8>>(start).zip(strings.iter().skip(known)) {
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

fn write_text(out: &mut RelWriter, field: usize, text: &str) -> Result<(), RelRangeError> {
    let start = out.push(&[text.as_bytes(), &[0]].concat());
    out.point(field, start)
}
