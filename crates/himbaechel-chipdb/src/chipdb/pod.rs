//! `#[repr(C, packed)]` mirrors of upstream nextpnr-himbaechel's chipdb.h (versions 6, 7 and 9);
//! field order is the file layout and must not change. Name fields are `i32` constids resolved
//! through `ConstIdDataPod`. Databases must come from upstream's `himbaechel_dbgen`.

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::relptr::{RelPtr, RelSlice};
use super::FormatVersion;

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct BelPinPod {
    /// Pin name (constid index).
    pub name: i32,
    /// Wire index in the tile's wire array.
    pub wire: i32,
    /// Port direction (PortType as i32).
    pub dir: i32,
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct BelDataPod {
    /// BEL name (constid index).
    pub name: i32,
    /// BEL type (constid index, e.g. "LUT6", "FF").
    pub bel_type: i32,
    pub z: i16,
    pub padding: i16,
    /// Flags: bits [7..0] for himbaechel use, [31..8] for user use.
    pub flags: u32,
    /// 64 bits of general data (first 32 bits).
    pub site: i32,
    /// 64 bits of general data (second 32 bits).
    pub checker_idx: i32,
    pub pins: RelSlice<BelPinPod>,
    pub extra_data: RelPtr<u8>,
}

impl BelDataPod {
    pub const FLAG_GLOBAL: u32 = 0x01;
    pub const FLAG_HIDDEN: u32 = 0x02;
    pub const FLAG_PKGPIN: u32 = 0x04;

    #[inline]
    pub fn bel_type(&self) -> i32 {
        self.bel_type
    }

    #[inline]
    pub fn z(&self) -> i16 {
        self.z
    }

    #[inline]
    pub fn name(&self) -> i32 {
        self.name
    }
}

impl BelPinPod {
    #[inline]
    pub fn name(&self) -> i32 {
        self.name
    }

    #[inline]
    pub fn dir(&self) -> i32 {
        self.dir
    }

    #[inline]
    pub fn wire(&self) -> i32 {
        self.wire
    }
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct BelPinRefPod {
    /// BEL index within the tile.
    pub bel: i32,
    /// Pin name (constid index).
    pub pin: i32,
}

impl BelPinRefPod {
    #[inline]
    pub fn bel(&self) -> i32 {
        self.bel
    }

    #[inline]
    pub fn pin(&self) -> i32 {
        self.pin
    }
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct TileWireDataPod {
    /// Wire name (constid index).
    pub name: i32,
    /// Wire type/category (constid index).
    pub wire_type: i32,
    pub tile_wire: i32,
    pub const_value: i32,
    pub flags: i32,
    /// Timing index; used only when wire is not part of a node.
    pub timing_idx: i32,
    /// PIPs that drive this wire (indices into tile's pip array).
    pub pips_uphill: RelSlice<i32>,
    /// PIPs driven by this wire (indices into tile's pip array).
    pub pips_downhill: RelSlice<i32>,
    pub bel_pins: RelSlice<BelPinRefPod>,
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct PipDataPod {
    /// Source wire index in the tile's wire array.
    pub src_wire: i32,
    /// Destination wire index in the tile's wire array.
    pub dst_wire: i32,
    pub pip_type: u32,
    pub flags: u32,
    /// Index into timing data (-1 if no timing data).
    pub timing_idx: i32,
    pub extra_data: RelPtr<u8>,
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct RelTileWireRefPod {
    /// Delta X from the reference tile.
    pub dx: i16,
    /// Delta Y from the reference tile.
    pub dy: i16,
    /// Wire index in the target tile's wire array.
    pub wire: i16,
}

/// Wires across tiles that form one logical routing node.
#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct NodeShapePod {
    pub tile_wires: RelSlice<RelTileWireRefPod>,
    pub timing_idx: i32,
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct GroupDataPod {
    /// Group name (constid index).
    pub name: i32,
    /// Group type (constid index).
    pub group_type: i32,
    pub group_bels: RelSlice<i32>,
    pub group_wires: RelSlice<i32>,
    pub group_pips: RelSlice<i32>,
    pub group_groups: RelSlice<i32>,
    pub extra_data: RelPtr<u8>,
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct TileTypePod {
    /// Tile type name (constid index).
    pub type_name: i32,
    pub bels: RelSlice<BelDataPod>,
    pub wires: RelSlice<TileWireDataPod>,
    pub pips: RelSlice<PipDataPod>,
    pub groups: RelSlice<GroupDataPod>,
    pub extra_data: RelPtr<u8>,
}

/// A wire reference within a tile routing shape, using relative node refs.
#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct RelNodeRefPod {
    /// Relative X-coord, or a special mode value.
    pub dx_mode: i16,
    /// Normally, relative Y-coord.
    pub dy: i16,
    /// Normally, node index in tile (x+dx, y+dy).
    pub wire: u16,
}

impl RelNodeRefPod {
    /// Wire is entirely internal to a single tile.
    pub const MODE_TILE_WIRE: i16 = 0x7000;
    /// This is the root; {wire, dy} form the node shape index.
    pub const MODE_IS_ROOT: i16 = 0x7001;
    /// Special case for row constant nets.
    pub const MODE_ROW_CONST: i16 = 0x7002;
    /// Special case for global constant nets.
    pub const MODE_GLB_CONST: i16 = 0x7003;
    /// Start of user-defined special modes.
    pub const MODE_USR_BEGIN: i16 = 0x7010;
}

/// The node references of consecutive wires. Tile shapes can share a chunk.
#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct NodeRefChunkPod {
    pub refs: [RelNodeRefPod; Self::WIRES],
}

impl NodeRefChunkPod {
    pub const WIRES: usize = 16;
}

/// The node references of a tile shape, by wire index. Versions 6 and 7 list the references,
/// and version 9 lists pointers to chunks. [`ChipDb::node_ref`](super::ChipDb::node_ref) reads both.
#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct WireToNodePod {
    offset: i32,
    length: u32,
}

impl WireToNodePod {
    pub const EMPTY: Self = Self {
        offset: 0,
        length: 0,
    };

    #[inline]
    pub(super) fn refs(&self) -> &RelSlice<RelNodeRefPod> {
        zerocopy::transmute_ref!(self)
    }

    #[inline]
    pub(super) fn chunks(&self) -> &RelSlice<RelPtr<NodeRefChunkPod>> {
        zerocopy::transmute_ref!(self)
    }

    #[inline(never)]
    fn chunked_node_ref(&self, wire: usize) -> Option<&RelNodeRefPod> {
        let chunk = self.chunks().get().get(wire / NodeRefChunkPod::WIRES)?;
        let refs = unsafe { &(*chunk.get()).refs };
        Some(&refs[wire % NodeRefChunkPod::WIRES])
    }

    /// Sound where [`RelSlice::get`] is, for a file of `version`.
    #[inline]
    pub(super) fn node_ref(&self, version: FormatVersion, wire: usize) -> Option<&RelNodeRefPod> {
        match version {
            FormatVersion::V6 | FormatVersion::V7 => self.refs().get().get(wire),
            FormatVersion::V9 => self.chunked_node_ref(wire),
        }
    }
}

/// Per-tile routing shape, mapping wires to nodes.
#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct TileRoutingShapePod {
    pub wire_to_node: WireToNodePod,
    pub timing_index: i32,
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct TileInstPod {
    /// Tile name prefix (constid index).
    pub name_prefix: i32,
    /// Index into `ChipInfoPod::tile_types`.
    pub tile_type: i32,
    /// Index into `ChipInfoPod::tile_shapes`.
    pub shape: i32,
    pub extra_data: RelPtr<u8>,
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct PadInfoPod {
    /// Package pin name (constid index).
    pub package_pin: i32,
    /// Tile name (constid index), as upstream `getBelByName` takes it.
    pub tile: i32,
    /// BEL name within the tile (constid index).
    pub bel: i32,
    /// Pin function name (constid index).
    pub pad_function: i32,
    pub pad_bank: i32,
    pub flags: u32,
    pub extra_data: RelPtr<u8>,
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct PackageInfoPod {
    /// Package name (constid index).
    pub name: i32,
    pub pads: RelSlice<PadInfoPod>,
    pub extra_data: RelPtr<u8>,
}

/// Four-corner timing value (fast/slow x min/max).
#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct TimingValue {
    pub fast_min: i32,
    pub fast_max: i32,
    pub slow_min: i32,
    pub slow_max: i32,
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct PipTimingPod {
    pub int_delay: TimingValue,
    pub in_cap: TimingValue,
    pub out_res: TimingValue,
    pub flags: u32,
}

impl PipTimingPod {
    pub const UNBUFFERED: u32 = 0x1;
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct NodeTimingPod {
    pub cap: TimingValue,
    pub res: TimingValue,
    pub delay: TimingValue,
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct CellPinCombArcPod {
    /// Input pin (constid index).
    pub input: i32,
    pub delay: TimingValue,
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct CellPinRegArcPod {
    /// Clock pin (constid index).
    pub clock: i32,
    pub edge: i32,
    pub setup: TimingValue,
    pub hold: TimingValue,
    pub clk_q: TimingValue,
}

/// Cell pin timing data.
#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct CellPinTimingPod {
    /// Pin name (constid index).
    pub pin: i32,
    /// Flags (FLAG_CLK = 1).
    pub flags: i32,
    pub comb_arcs: RelSlice<CellPinCombArcPod>,
    pub reg_arcs: RelSlice<CellPinRegArcPod>,
}

impl CellPinTimingPod {
    pub const FLAG_CLK: i32 = 1;
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct CellTimingPod {
    /// Type variant (constid index).
    pub type_variant: i32,
    pub pins: RelSlice<CellPinTimingPod>,
}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct SpeedGradePod {
    /// Speed grade name (constid index).
    pub name: i32,
    pub pip_classes: RelSlice<PipTimingPod>,
    pub node_classes: RelSlice<NodeTimingPod>,
    pub cell_types: RelSlice<CellTimingPod>,
    pub extra_data: RelPtr<u8>,
}

/// Constid strings. Ids `1..known_id_count` are compiled into C++ nextpnr from the uarch's
/// `constids.inc` and absent from the file; supply them via
/// [`ChipDb::load_with_known_constids`](super::ChipDb::load_with_known_constids).
#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct ConstIdDataPod {
    /// Number of ids the arch compiles in ahead of `bba_ids`.
    pub known_id_count: i32,
    /// ID strings, one RelPtr per constid index.
    pub bba_ids: RelSlice<RelPtr<u8>>,
}

/// Root structure, as far as every version has the same layout; the file starts with a
/// `RelPtr<ChipInfoPod>` at offset 0.
#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct ChipInfoPod {
    /// Magic number (must be 0x00ca7ca7).
    pub magic: i32,
    /// Format version number (must be in [`FormatVersion::ALL`](super::FormatVersion::ALL)).
    pub version: i32,
    /// Grid width in tiles.
    pub width: i32,
    /// Grid height in tiles.
    pub height: i32,
    /// Micro-architecture name (null-terminated string).
    pub uarch: RelPtr<u8>,
    /// Chip name (null-terminated string).
    pub name: RelPtr<u8>,
    /// Generator tool name (null-terminated string).
    pub generator: RelPtr<u8>,
    pub tile_types: RelSlice<TileTypePod>,
    /// Array of tile instances (one per grid position).
    pub tile_insts: RelSlice<TileInstPod>,
    pub node_shapes: RelSlice<NodeShapePod>,
    pub tile_shapes: RelSlice<TileRoutingShapePod>,
    pub packages: RelSlice<PackageInfoPod>,
    pub speed_grades: RelSlice<SpeedGradePod>,
}

/// A part number, with the package and the speed grade that it stands for.
#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct PartNumberPod {
    pub name: RelPtr<u8>,
    pub package: RelPtr<u8>,
    pub speed_grade: RelPtr<u8>,
    pub device: RelPtr<u8>,
}

/// The part of the root structure that only version 9 has, after [`ChipInfoPod`].
#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct ChipInfoPartNumbersPod {
    pub part_numbers: RelSlice<PartNumberPod>,
}

/// The end of the root structure. Version 9 has [`ChipInfoPartNumbersPod`] in front of it.
#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct ChipInfoTailPod {
    pub extra_constids: RelPtr<ConstIdDataPod>,
    pub extra_data: RelPtr<u8>,
}

const _: () = {
    assert!(std::mem::size_of::<RelPtr<u8>>() == 4);
    assert!(std::mem::size_of::<RelSlice<u8>>() == 8);

    assert!(std::mem::size_of::<BelPinPod>() == 12);
    assert!(std::mem::size_of::<BelDataPod>() == 36);
    assert!(std::mem::size_of::<BelPinRefPod>() == 8);
    assert!(std::mem::size_of::<TileWireDataPod>() == 48);
    assert!(std::mem::size_of::<PipDataPod>() == 24);
    assert!(std::mem::size_of::<RelTileWireRefPod>() == 6);
    assert!(std::mem::size_of::<NodeShapePod>() == 12);
    assert!(std::mem::size_of::<GroupDataPod>() == 44);
    assert!(std::mem::size_of::<TileTypePod>() == 40);
    assert!(std::mem::size_of::<RelNodeRefPod>() == 6);
    assert!(std::mem::size_of::<NodeRefChunkPod>() == 96);
    assert!(std::mem::size_of::<TileRoutingShapePod>() == 12);
    assert!(std::mem::size_of::<TileInstPod>() == 16);
    assert!(std::mem::size_of::<PadInfoPod>() == 28);
    assert!(std::mem::size_of::<PackageInfoPod>() == 16);
    assert!(std::mem::size_of::<TimingValue>() == 16);
    assert!(std::mem::size_of::<PipTimingPod>() == 52);
    assert!(std::mem::size_of::<NodeTimingPod>() == 48);
    assert!(std::mem::size_of::<CellPinCombArcPod>() == 20);
    assert!(std::mem::size_of::<CellPinRegArcPod>() == 56);
    assert!(std::mem::size_of::<CellPinTimingPod>() == 24);
    assert!(std::mem::size_of::<CellTimingPod>() == 12);
    assert!(std::mem::size_of::<SpeedGradePod>() == 32);
    assert!(std::mem::size_of::<ConstIdDataPod>() == 12);
    assert!(std::mem::size_of::<ChipInfoPod>() == 76);
    assert!(std::mem::size_of::<PartNumberPod>() == 16);
    assert!(std::mem::size_of::<ChipInfoPartNumbersPod>() == 8);
    assert!(std::mem::size_of::<ChipInfoTailPod>() == 8);
};
