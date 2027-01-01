//! Bounds, alignment and index checks every chip database passes before `ChipDb` trusts it.

use std::fmt;
use std::mem::{align_of, offset_of, size_of};

use zerocopy::error::ConvertError;
use zerocopy::{FromBytes, Immutable, KnownLayout, Unaligned};

use super::pod::{
    BelDataPod, BelPinPod, BelPinRefPod, CellPinTimingPod, CellTimingPod, ChipInfoPod,
    ChipInfoTailPod, ConstIdDataPod, GroupDataPod, NodeRefChunkPod, NodeShapePod, PackageInfoPod,
    PadInfoPod, PipDataPod, RelNodeRefPod, RelTileWireRefPod, SpeedGradePod, TileInstPod,
    TileRoutingShapePod, TileTypePod, TileWireDataPod,
};
use super::relptr::{RelPtr, RelSlice};
use super::{ChipDb, ChipDbError, FormatVersion, RawRecords, CHIPDB_MAGIC};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathSegment {
    Field(&'static str),
    Index(u32),
}

/// The field a fault sits in, displayed as `chip_info.tile_types[3].pips[17].src_wire`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldPath(Vec<PathSegment>);

impl FieldPath {
    pub fn segments(&self) -> &[PathSegment] {
        &self.0
    }
}

impl fmt::Display for FieldPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (position, segment) in self.0.iter().enumerate() {
            match segment {
                PathSegment::Field(name) if position == 0 => write!(f, "{name}")?,
                PathSegment::Field(name) => write!(f, ".{name}")?,
                PathSegment::Index(index) => write!(f, "[{index}]")?,
            }
        }
        Ok(())
    }
}

/// What is wrong with the field a [`ChipDbError::Malformed`] names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// The bytes `start..end` the field refers to are not inside the `len`-byte buffer.
    OutOfBounds { start: i64, end: i64, len: usize },
    /// A slice of `i32` starts at a byte offset that is not a multiple of `align`.
    Misaligned { align: usize },
    /// A product of file values does not fit the type the accessors compute it in.
    Overflow,
    /// No NUL byte follows the start of the string inside the buffer.
    Unterminated,
    /// A pointer the accessors require is null.
    Null,
    /// The value is used as an index into a table of `len` entries.
    IndexOutOfRange { index: i64, len: usize },
    /// The constid names a null entry of the id table.
    MissingConstId { index: i32 },
    /// `tile_insts` must hold `width * height` tiles, both positive.
    GridMismatch {
        width: i32,
        height: i32,
        tiles: usize,
    },
    /// A node member's root wire is not marked as the root of a node.
    NotNodeRoot,
    /// The bytes of a string are not UTF-8.
    NotUtf8,
    /// A PIP inside a site has a flag, a site or a feature.
    NamedInternalPip,
    /// A setting is a word and also has options.
    WordWithOptions,
    /// The lists of the section up to this one are together longer than the section, so
    /// some of them share bytes.
    SharedList,
}

/// Check `bytes` as a himbaechel chip database and return the position of its `ChipInfoPod`
/// and its format version.
pub(super) fn validate(bytes: &[u8]) -> Result<(usize, FormatVersion), ChipDbError> {
    let Ok((root, _)) = RelPtr::<ChipInfoPod>::ref_from_prefix(bytes) else {
        return Err(ChipDbError::TooSmall {
            size: bytes.len(),
            min: size_of::<RelPtr<ChipInfoPod>>(),
        });
    };
    let v = Validator::new(bytes);
    let (chip_info, chip) = v.pointee::<ChipInfoPod>(&Site::root("root", 0), root.offset)?;
    if chip.magic != CHIPDB_MAGIC {
        return Err(ChipDbError::MagicMismatch {
            expected: CHIPDB_MAGIC as u32,
            got: chip.magic as u32,
        });
    }
    let version = FormatVersion::from_number(chip.version)
        .ok_or(ChipDbError::VersionMismatch { got: chip.version })?;
    let at = Site::root("chip_info", chip_info);
    let (tail_start, tail) = v.pointee::<ChipInfoTailPod>(&at, version.tail_offset() as i32)?;
    let tail_at = at.at(tail_start);
    chip.walk(&v, &at)?;
    tail.walk(&v, &tail_at)?;
    let constids = v.constids(tail, &tail_at)?;
    v.indices(chip, &at, version, &constids)?;
    Ok((chip_info, version))
}

#[derive(Clone, Copy)]
enum Trail<'p> {
    Root(&'static str),
    Field(&'p Site<'p>, &'static str),
    Index(&'p Site<'p>, u32),
}

#[derive(Clone, Copy)]
pub(crate) struct Site<'p> {
    trail: Trail<'p>,
    pos: usize,
}

impl Site<'_> {
    pub(crate) fn root(name: &'static str, pos: usize) -> Self {
        Site {
            trail: Trail::Root(name),
            pos,
        }
    }

    pub(crate) fn field(&self, name: &'static str, offset: usize) -> Site<'_> {
        Site {
            trail: Trail::Field(self, name),
            pos: self.pos + offset,
        }
    }

    fn index(&self, index: u32, pos: usize) -> Site<'_> {
        Site {
            trail: Trail::Index(self, index),
            pos,
        }
    }

    fn at(&self, pos: usize) -> Self {
        Site {
            trail: self.trail,
            pos,
        }
    }

    fn target(&self, offset: i32) -> Result<i64, ChipDbError> {
        (self.pos as i64)
            .checked_add(i64::from(offset))
            .ok_or_else(|| self.fault(Fault::Overflow))
    }

    pub(crate) fn fault(&self, fault: Fault) -> ChipDbError {
        ChipDbError::Malformed {
            field: self.path(),
            offset: self.pos,
            fault,
        }
    }

    fn path(&self) -> FieldPath {
        let mut segments = Vec::new();
        let mut site = self;
        loop {
            match site.trail {
                Trail::Root(name) => {
                    segments.push(PathSegment::Field(name));
                    break;
                }
                Trail::Field(parent, name) => {
                    segments.push(PathSegment::Field(name));
                    site = parent;
                }
                Trail::Index(parent, index) => {
                    segments.push(PathSegment::Index(index));
                    site = parent;
                }
            }
        }
        segments.reverse();
        FieldPath(segments)
    }
}

macro_rules! field {
    ($site:expr, $pod:ty, $field:ident) => {
        $site.field(stringify!($field), offset_of!($pod, $field))
    };
}
pub(crate) use field;

/// The field of `$item` as an index into a table of `$len` entries.
macro_rules! checked_index {
    ($site:expr, $pod:ty, $item:ident.$field:ident, $len:expr) => {
        index(&field!($site, $pod, $field), $item.$field.into(), $len)
    };
}

pub(crate) struct Items<'a, T> {
    start: usize,
    pub(crate) items: &'a [T],
}

impl<'a, T> Items<'a, T> {
    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    pub(crate) fn site<'s>(&self, at: &'s Site<'s>, index: usize) -> Site<'s> {
        at.index(index as u32, self.start + index * size_of::<T>())
    }

    pub(crate) fn sites<'s>(&self, at: &'s Site<'s>) -> impl Iterator<Item = (Site<'s>, &'a T)> + 's
    where
        'a: 's,
    {
        let positions = (self.start..).step_by(size_of::<T>());
        (0u32..)
            .zip(positions)
            .zip(self.items)
            .map(move |((index, pos), item)| (at.index(index, pos), item))
    }
}

pub(crate) fn index(at: &Site<'_>, value: i64, len: usize) -> Result<usize, ChipDbError> {
    usize::try_from(value)
        .ok()
        .filter(|&index| index < len)
        .ok_or_else(|| at.fault(Fault::IndexOutOfRange { index: value, len }))
}

pub(crate) struct Validator<'a> {
    bytes: &'a [u8],
    last_nul: Option<usize>,
}

impl<'a> Validator<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Self {
            bytes,
            last_nul: bytes.iter().rposition(|&byte| byte == 0),
        }
    }

    fn tail(&self, start: i64) -> Option<(usize, &'a [u8])> {
        let start = usize::try_from(start).ok()?;
        Some((start, self.bytes.get(start..)?))
    }

    fn out_of_bounds(&self, at: &Site<'_>, start: i64, size: u64) -> ChipDbError {
        at.fault(Fault::OutOfBounds {
            start,
            end: start.saturating_add_unsigned(size),
            len: self.bytes.len(),
        })
    }

    pub(crate) fn pointee<T: FromBytes + KnownLayout + Immutable + Unaligned>(
        &self,
        at: &Site<'_>,
        offset: i32,
    ) -> Result<(usize, &'a T), ChipDbError> {
        let start = at.target(offset)?;
        self.tail(start)
            .and_then(|(pos, tail)| Some((pos, T::ref_from_prefix(tail).ok()?.0)))
            .ok_or_else(|| self.out_of_bounds(at, start, size_of::<T>() as u64))
    }

    pub(crate) fn slice<T: FromBytes + KnownLayout + Immutable>(
        &self,
        at: &Site<'_>,
        slice: &RelSlice<T>,
    ) -> Result<Items<'a, T>, ChipDbError> {
        if slice.is_empty() {
            return Ok(Items {
                start: 0,
                items: &[],
            });
        }
        let start = at.target(slice.offset)?;
        let out_of_bounds =
            || self.out_of_bounds(at, start, u64::from(slice.length) * size_of::<T>() as u64);
        let (pos, tail) = self.tail(start).ok_or_else(out_of_bounds)?;
        match <[T]>::ref_from_prefix_with_elems(tail, slice.len()) {
            Ok((items, _)) => Ok(Items { start: pos, items }),
            Err(ConvertError::Alignment(_)) => Err(at.fault(Fault::Misaligned {
                align: align_of::<T>(),
            })),
            Err(ConvertError::Size(_)) => Err(out_of_bounds()),
            Err(ConvertError::Validity(never)) => match never {},
        }
    }

    fn nested<T: Walk>(&self, at: &Site<'_>, slice: &RelSlice<T>) -> Result<(), ChipDbError> {
        for (site, item) in self.slice(at, slice)?.sites(at) {
            item.walk(self, &site)?;
        }
        Ok(())
    }

    fn flat<T: FromBytes + KnownLayout + Immutable>(
        &self,
        at: &Site<'_>,
        slice: &RelSlice<T>,
    ) -> Result<(), ChipDbError> {
        self.slice(at, slice).map(drop)
    }

    fn opt_nested<T: Walk>(&self, at: &Site<'_>, ptr: &RelPtr<T>) -> Result<(), ChipDbError> {
        if ptr.offset == 0 {
            return Ok(());
        }
        let (start, value) = self.pointee::<T>(at, ptr.offset)?;
        value.walk(self, &at.at(start))
    }

    fn blob(&self, at: &Site<'_>, ptr: &RelPtr<u8>) -> Result<(), ChipDbError> {
        match ptr.offset {
            0 => Ok(()),
            offset => self.byte(at, offset).map(drop),
        }
    }

    fn byte(&self, at: &Site<'_>, offset: i32) -> Result<(usize, &'a [u8]), ChipDbError> {
        let start = at.target(offset)?;
        self.tail(start)
            .filter(|(_, tail)| !tail.is_empty())
            .ok_or_else(|| self.out_of_bounds(at, start, 1))
    }

    fn string(&self, at: &Site<'_>, ptr: &RelPtr<u8>) -> Result<(), ChipDbError> {
        match ptr.offset {
            0 => Err(at.fault(Fault::Null)),
            _ => self.opt_string(at, ptr),
        }
    }

    fn opt_string(&self, at: &Site<'_>, ptr: &RelPtr<u8>) -> Result<(), ChipDbError> {
        if ptr.offset == 0 {
            return Ok(());
        }
        let (start, _) = self.byte(at, ptr.offset)?;
        match self.last_nul {
            Some(nul) if start <= nul => Ok(()),
            _ => Err(at.fault(Fault::Unterminated)),
        }
    }

    fn strings(&self, at: &Site<'_>, slice: &RelSlice<RelPtr<u8>>) -> Result<(), ChipDbError> {
        for (site, ptr) in self.slice(at, slice)?.sites(at) {
            self.opt_string(&site, ptr)?;
        }
        Ok(())
    }

    fn indices(
        &self,
        chip: &ChipInfoPod,
        at: &Site<'_>,
        version: FormatVersion,
        constids: &ConstIds<'_>,
    ) -> Result<(), ChipDbError> {
        let types_at = field!(at, ChipInfoPod, tile_types);
        let types = self.slice(&types_at, &chip.tile_types)?;
        let mut type_wires = Vec::with_capacity(types.len());
        for (site, tile_type) in types.sites(&types_at) {
            type_wires.push(self.tile_type(&site, tile_type)?);
        }

        let shapes_at = field!(at, ChipInfoPod, tile_shapes);
        let shapes = self.slice(&shapes_at, &chip.tile_shapes)?;
        for (site, shape) in shapes.sites(&shapes_at) {
            self.node_refs(&site, shape, version, |_, _| Ok(()))?;
        }

        let node_shapes_at = field!(at, ChipInfoPod, node_shapes);
        let node_shapes = self.slice(&node_shapes_at, &chip.node_shapes)?;
        let mut node_members = Vec::with_capacity(node_shapes.len());
        for (site, node_shape) in node_shapes.sites(&node_shapes_at) {
            let members_at = field!(site, NodeShapePod, tile_wires);
            node_members.push(self.slice(&members_at, &node_shape.tile_wires)?);
        }

        let insts_at = field!(at, ChipInfoPod, tile_insts);
        let insts = self.slice(&insts_at, &chip.tile_insts)?;
        let grid = Grid::of(chip, at, insts.len())?;
        let mut tiles = Vec::with_capacity(insts.len());
        for (site, inst) in insts.sites(&insts_at) {
            let tile_type = checked_index!(site, TileInstPod, inst.tile_type, types.len())?;
            let shape = checked_index!(site, TileInstPod, inst.shape, shapes.len())?;
            constids.check(&field!(site, TileInstPod, name_prefix), inst.name_prefix)?;
            tiles.push(Tile {
                wires: type_wires[tile_type],
                shape,
            });
        }

        let fabric = Fabric {
            validator: self,
            version,
            grid,
            min_tile_wires: tiles.iter().map(|tile| tile.wires).min().unwrap_or(0),
            tiles,
            shapes_at,
            shapes,
            node_shapes_at,
            node_shapes,
            node_bounds: node_members
                .iter()
                .map(|members| NodeBounds::of(members.items))
                .collect(),
            node_members,
        };
        fabric.check_nodes()
    }

    /// Calls `visit` for each run of node references that lies in one piece in the file.
    fn node_refs(
        &self,
        shape_at: &Site<'_>,
        shape: &TileRoutingShapePod,
        version: FormatVersion,
        mut visit: impl FnMut(&Site<'_>, Items<'a, RelNodeRefPod>) -> Result<(), ChipDbError>,
    ) -> Result<(), ChipDbError> {
        let at = field!(shape_at, TileRoutingShapePod, wire_to_node);
        match version {
            FormatVersion::V6 | FormatVersion::V7 => {
                visit(&at, self.slice(&at, shape.wire_to_node.refs())?)
            }
            FormatVersion::V8 | FormatVersion::V9 => {
                for (site, chunk) in self.slice(&at, shape.wire_to_node.chunks())?.sites(&at) {
                    visit(&site, self.chunk(&site, chunk)?)?;
                }
                Ok(())
            }
        }
    }

    fn chunk(
        &self,
        at: &Site<'_>,
        chunk: &RelPtr<NodeRefChunkPod>,
    ) -> Result<Items<'a, RelNodeRefPod>, ChipDbError> {
        if chunk.offset == 0 {
            return Err(at.fault(Fault::Null));
        }
        let (start, chunk) = self.pointee::<NodeRefChunkPod>(at, chunk.offset)?;
        let items = &chunk.refs;
        Ok(Items { start, items })
    }

    fn constids(&self, tail: &ChipInfoTailPod, at: &Site<'_>) -> Result<ConstIds<'a>, ChipDbError> {
        if tail.extra_constids.offset == 0 {
            return Ok(ConstIds {
                known: 0,
                embedded: &[],
            });
        }
        let ptr_at = field!(at, ChipInfoTailPod, extra_constids);
        let (start, data) = self.pointee::<ConstIdDataPod>(&ptr_at, tail.extra_constids.offset)?;
        let embedded = self
            .slice(
                &field!(ptr_at.at(start), ConstIdDataPod, bba_ids),
                &data.bba_ids,
            )?
            .items;
        Ok(ConstIds {
            known: data.known_id_count.max(0) as usize,
            embedded,
        })
    }

    fn tile_type(&self, at: &Site<'_>, tile_type: &TileTypePod) -> Result<usize, ChipDbError> {
        let bels_at = field!(at, TileTypePod, bels);
        let bels = self.slice(&bels_at, &tile_type.bels)?;
        let wires_at = field!(at, TileTypePod, wires);
        let wires = self.slice(&wires_at, &tile_type.wires)?;
        let pips_at = field!(at, TileTypePod, pips);
        let pips = self.slice(&pips_at, &tile_type.pips)?;

        for (site, bel) in bels.sites(&bels_at) {
            let pins_at = field!(site, BelDataPod, pins);
            for (pin_at, pin) in self.slice(&pins_at, &bel.pins)?.sites(&pins_at) {
                checked_index!(pin_at, BelPinPod, pin.wire, wires.len())?;
            }
        }

        for (site, wire) in wires.sites(&wires_at) {
            let uphill_at = field!(site, TileWireDataPod, pips_uphill);
            let downhill_at = field!(site, TileWireDataPod, pips_downhill);
            for (list_at, list) in [
                (uphill_at, &wire.pips_uphill),
                (downhill_at, &wire.pips_downhill),
            ] {
                for (pip_at, &pip) in self.slice(&list_at, list)?.sites(&list_at) {
                    index(&pip_at, pip.into(), pips.len())?;
                }
            }
            let refs_at = field!(site, TileWireDataPod, bel_pins);
            for (ref_at, bel_pin) in self.slice(&refs_at, &wire.bel_pins)?.sites(&refs_at) {
                checked_index!(ref_at, BelPinRefPod, bel_pin.bel, bels.len())?;
            }
        }

        for (site, pip) in pips.sites(&pips_at) {
            checked_index!(site, PipDataPod, pip.src_wire, wires.len())?;
            checked_index!(site, PipDataPod, pip.dst_wire, wires.len())?;
        }
        Ok(wires.len())
    }
}

struct ConstIds<'a> {
    known: usize,
    embedded: &'a [RelPtr<u8>],
}

impl ConstIds<'_> {
    fn check(&self, at: &Site<'_>, id: i32) -> Result<(), ChipDbError> {
        let entry = index(at, id.into(), self.known + self.embedded.len())?;
        let null = entry
            .checked_sub(self.known)
            .and_then(|embedded| self.embedded.get(embedded))
            .is_some_and(|ptr| ptr.offset == 0);
        if null {
            return Err(at.fault(Fault::MissingConstId { index: id }));
        }
        Ok(())
    }
}

struct Grid {
    width: usize,
    height: usize,
}

impl Grid {
    fn of(chip: &ChipInfoPod, at: &Site<'_>, tiles: usize) -> Result<Self, ChipDbError> {
        let (width, height) = (chip.width, chip.height);
        let area = width
            .checked_mul(height)
            .ok_or_else(|| field!(at, ChipInfoPod, width).fault(Fault::Overflow))?;
        match (
            usize::try_from(width),
            usize::try_from(height),
            usize::try_from(area),
        ) {
            (Ok(w), Ok(h), Ok(area)) if w > 0 && h > 0 && area == tiles => Ok(Self {
                width: w,
                height: h,
            }),
            _ => Err(
                field!(at, ChipInfoPod, tile_insts).fault(Fault::GridMismatch {
                    width,
                    height,
                    tiles,
                }),
            ),
        }
    }

    fn relative(
        &self,
        (x, y): (usize, usize),
        (dx_at, dy_at): (&Site<'_>, &Site<'_>),
        dx: i16,
        dy: i16,
    ) -> Result<usize, ChipDbError> {
        match dx {
            RelNodeRefPod::MODE_ROW_CONST => Ok(y * self.width),
            RelNodeRefPod::MODE_GLB_CONST => Ok(0),
            _ => {
                let tx = index(dx_at, x as i64 + i64::from(dx), self.width)?;
                let ty = index(dy_at, y as i64 + i64::from(dy), self.height)?;
                Ok(ty * self.width + tx)
            }
        }
    }
}

struct Tile {
    wires: usize,
    shape: usize,
}

#[derive(Clone, Copy)]
enum NodeBounds {
    Empty,
    Regular {
        min_dx: i32,
        max_dx: i32,
        min_dy: i32,
        max_dy: i32,
        max_wire: usize,
    },
    Special,
}

impl NodeBounds {
    fn of(members: &[RelTileWireRefPod]) -> Self {
        if members.is_empty() {
            return Self::Empty;
        }
        let mut min_dx = i32::MAX;
        let mut max_dx = i32::MIN;
        let mut min_dy = i32::MAX;
        let mut max_dy = i32::MIN;
        let mut max_wire = 0usize;
        for member in members {
            let dx = member.dx;
            if dx == RelNodeRefPod::MODE_ROW_CONST
                || dx == RelNodeRefPod::MODE_GLB_CONST
                || member.wire < 0
            {
                return Self::Special;
            }
            let dx = i32::from(dx);
            let dy = i32::from(member.dy);
            min_dx = min_dx.min(dx);
            max_dx = max_dx.max(dx);
            min_dy = min_dy.min(dy);
            max_dy = max_dy.max(dy);
            max_wire = max_wire.max(member.wire as usize);
        }
        Self::Regular {
            min_dx,
            max_dx,
            min_dy,
            max_dy,
            max_wire,
        }
    }
}

struct Fabric<'a, 'p> {
    validator: &'p Validator<'a>,
    version: FormatVersion,
    grid: Grid,
    min_tile_wires: usize,
    tiles: Vec<Tile>,
    shapes_at: Site<'p>,
    shapes: Items<'a, TileRoutingShapePod>,
    node_shapes_at: Site<'p>,
    node_shapes: Items<'a, NodeShapePod>,
    node_bounds: Vec<NodeBounds>,
    node_members: Vec<Items<'a, RelTileWireRefPod>>,
}

const PARALLEL_TILE_THRESHOLD: usize = 256;

impl Fabric<'_, '_> {
    fn check_nodes(&self) -> Result<(), ChipDbError> {
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let first_bad = if self.tiles.len() < PARALLEL_TILE_THRESHOLD || cores <= 1 {
            self.find_bad_tile(0..self.tiles.len())
        } else {
            let step = self.tiles.len().div_ceil(cores);
            std::thread::scope(|scope| {
                let mut handles = Vec::with_capacity(cores - 1);
                let mut start = 0;
                for _ in 1..cores {
                    let end = (start + step).min(self.tiles.len());
                    if start >= end {
                        break;
                    }
                    handles.push(scope.spawn(move || self.find_bad_tile(start..end)));
                    start = end;
                }
                let mut earliest = self.find_bad_tile(start..self.tiles.len());
                for handle in handles {
                    if let Some(tile) = handle.join().expect("node validator worker finishes") {
                        earliest = Some(earliest.map_or(tile, |cur| cur.min(tile)));
                    }
                }
                earliest
            })
        };
        first_bad.map_or(Ok(()), |tile| Err(self.fault_in(tile)))
    }

    fn find_bad_tile(&self, tiles: std::ops::Range<usize>) -> Option<usize> {
        let width = self.grid.width;
        let mut x = tiles.start % width;
        let mut y = tiles.start / width;
        for tile in tiles {
            if !self.check_tile_fast(tile, x, y) {
                return Some(tile);
            }
            x += 1;
            if x == width {
                x = 0;
                y += 1;
            }
        }
        None
    }

    fn check_tile_fast(&self, tile: usize, x: usize, y: usize) -> bool {
        let shape = &self.shapes.items[self.tiles[tile].shape];
        shape
            .wire_to_node
            .for_each_ref(self.version, None, |_, node_ref| match node_ref.dx_mode {
                RelNodeRefPod::MODE_TILE_WIRE => true,
                RelNodeRefPod::MODE_IS_ROOT => self.check_root_fast(tile, x, y, node_ref),
                _ => self.check_member_fast(x, y, node_ref),
            })
    }

    fn check_root_fast(&self, tile: usize, x: usize, y: usize, node_ref: &RelNodeRefPod) -> bool {
        let node = ChipDb::node_shape_idx(node_ref) as usize;
        let Some(&bounds) = self.node_bounds.get(node) else {
            return false;
        };
        match bounds {
            NodeBounds::Empty => true,
            NodeBounds::Regular {
                min_dx,
                max_dx,
                min_dy,
                max_dy,
                max_wire,
            } => {
                let (w, h) = (self.grid.width as i64, self.grid.height as i64);
                let (x, y) = (x as i64, y as i64);
                if x + i64::from(min_dx) < 0
                    || x + i64::from(max_dx) >= w
                    || y + i64::from(min_dy) < 0
                    || y + i64::from(max_dy) >= h
                {
                    return false;
                }
                if max_wire < self.min_tile_wires {
                    return true;
                }
                let width = self.grid.width as isize;
                let base = tile as isize;
                self.node_members[node].items.iter().all(|member| {
                    let target =
                        (base + isize::from(member.dx) + isize::from(member.dy) * width) as usize;
                    (member.wire as usize) < self.tiles[target].wires
                })
            }
            NodeBounds::Special => self.check_root_special(x, y, node),
        }
    }

    fn check_root_special(&self, x: usize, y: usize, node: usize) -> bool {
        let (w, h) = (self.grid.width, self.grid.height);
        self.node_members[node].items.iter().all(|member| {
            let Some(target) = relative_fast(x, y, w, h, member.dx, member.dy) else {
                return false;
            };
            usize::try_from(member.wire).is_ok_and(|wire| wire < self.tiles[target].wires)
        })
    }

    #[inline]
    fn check_member_fast(&self, x: usize, y: usize, node_ref: &RelNodeRefPod) -> bool {
        let Some(target) = relative_fast(
            x,
            y,
            self.grid.width,
            self.grid.height,
            node_ref.dx_mode,
            node_ref.dy,
        ) else {
            return false;
        };
        let target = &self.tiles[target];
        let wire = usize::from(node_ref.wire);
        if wire >= target.wires {
            return false;
        }
        let wire_to_node = &self.shapes.items[target.shape].wire_to_node;
        matches!(
            wire_to_node.node_ref(self.version, wire),
            Some(root) if root.dx_mode == RelNodeRefPod::MODE_IS_ROOT
        )
    }

    #[cold]
    fn fault_in(&self, tile: usize) -> ChipDbError {
        let entry = &self.tiles[tile];
        let xy = (tile % self.grid.width, tile / self.grid.width);
        let shape_at = self.shapes.site(&self.shapes_at, entry.shape);
        let shape = &self.shapes.items[entry.shape];
        self.validator
            .node_refs(&shape_at, shape, self.version, |at, refs| {
                self.check_refs(at, &refs, xy)
            })
            .expect_err("both checks of a tile agree that it has a fault")
    }

    fn check_refs(
        &self,
        at: &Site<'_>,
        refs: &Items<'_, RelNodeRefPod>,
        xy: (usize, usize),
    ) -> Result<(), ChipDbError> {
        for (site, node_ref) in refs.sites(at) {
            match node_ref.dx_mode {
                RelNodeRefPod::MODE_TILE_WIRE => {}
                RelNodeRefPod::MODE_IS_ROOT => self.check_root(&site, node_ref, xy)?,
                _ => self.check_member(&site, node_ref, xy)?,
            }
        }
        Ok(())
    }

    fn check_root(
        &self,
        at: &Site<'_>,
        node_ref: &RelNodeRefPod,
        xy: (usize, usize),
    ) -> Result<(), ChipDbError> {
        let node = ChipDb::node_shape_idx(node_ref);
        let node = index(at, node.into(), self.node_shapes.len())?;
        let node_at = self.node_shapes.site(&self.node_shapes_at, node);
        let members_at = field!(node_at, NodeShapePod, tile_wires);
        for (site, member) in self.node_members[node].sites(&members_at) {
            let dx_at = field!(site, RelTileWireRefPod, dx);
            let dy_at = field!(site, RelTileWireRefPod, dy);
            let target = self
                .grid
                .relative(xy, (&dx_at, &dy_at), member.dx, member.dy)?;
            checked_index!(
                site,
                RelTileWireRefPod,
                member.wire,
                self.tiles[target].wires
            )?;
        }
        Ok(())
    }

    fn check_member(
        &self,
        at: &Site<'_>,
        node_ref: &RelNodeRefPod,
        xy: (usize, usize),
    ) -> Result<(), ChipDbError> {
        let dx_at = field!(at, RelNodeRefPod, dx_mode);
        let dy_at = field!(at, RelNodeRefPod, dy);
        let target = self
            .grid
            .relative(xy, (&dx_at, &dy_at), node_ref.dx_mode, node_ref.dy)?;
        let target = &self.tiles[target];
        let wire = checked_index!(at, RelNodeRefPod, node_ref.wire, target.wires)?;
        let wire_to_node = &self.shapes.items[target.shape].wire_to_node;
        let root = wire_to_node.node_ref(self.version, wire);
        match root.map(|root| root.dx_mode) {
            Some(RelNodeRefPod::MODE_IS_ROOT) => Ok(()),
            _ => Err(at.fault(Fault::NotNodeRoot)),
        }
    }
}

#[inline]
fn relative_fast(x: usize, y: usize, w: usize, h: usize, dx: i16, dy: i16) -> Option<usize> {
    match dx {
        RelNodeRefPod::MODE_ROW_CONST => Some(y * w),
        RelNodeRefPod::MODE_GLB_CONST => Some(0),
        _ => {
            let tx = usize::try_from(x as i64 + i64::from(dx)).ok()?;
            let ty = usize::try_from(y as i64 + i64::from(dy)).ok()?;
            (tx < w && ty < h).then_some(ty * w + tx)
        }
    }
}

trait Walk: FromBytes + KnownLayout + Immutable + Unaligned {
    fn walk(&self, v: &Validator<'_>, at: &Site<'_>) -> Result<(), ChipDbError>;
}

macro_rules! walk {
    ($($pod:ty { $($field:ident: $kind:ident),* $(,)? })*) => {$(
        impl Walk for $pod {
            fn walk(&self, v: &Validator<'_>, at: &Site<'_>) -> Result<(), ChipDbError> {
                $(v.$kind(&field!(at, $pod, $field), &self.$field)?;)*
                Ok(())
            }
        }
    )*};
}

walk! {
    ChipInfoPod {
        uarch: string,
        name: string,
        generator: opt_string,
        tile_types: nested,
        tile_insts: nested,
        node_shapes: nested,
        tile_shapes: flat,
        packages: nested,
        speed_grades: nested,
    }
    ChipInfoTailPod {
        extra_constids: opt_nested,
        extra_data: blob,
    }
    ConstIdDataPod { bba_ids: strings }
    TileTypePod { bels: nested, wires: nested, pips: nested, groups: nested, extra_data: blob }
    BelDataPod { pins: flat, extra_data: blob }
    TileWireDataPod { pips_uphill: flat, pips_downhill: flat, bel_pins: flat }
    PipDataPod { extra_data: blob }
    GroupDataPod {
        group_bels: flat,
        group_wires: flat,
        group_pips: flat,
        group_groups: flat,
        extra_data: blob,
    }
    NodeShapePod { tile_wires: flat }
    TileInstPod { extra_data: blob }
    PackageInfoPod { pads: nested, extra_data: blob }
    PadInfoPod { extra_data: blob }
    SpeedGradePod { pip_classes: flat, node_classes: flat, cell_types: nested, extra_data: blob }
    CellTimingPod { pins: nested }
    CellPinTimingPod { comb_arcs: flat, reg_arcs: flat }
}
