//! `#[repr(C, packed)]` mirrors of upstream nextpnr-himbaechel's chipdb.h (versions 6, 7 and 9);
//! field order is the file layout and must not change. Name fields are `i32` constids resolved
//! through `ConstIdDataPod`. Databases must come from upstream's `himbaechel_dbgen`.

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::relptr::{RelPtr, RelSlice};
use super::FormatVersion;

/// Structs that are read in place from the file, which gives them no alignment.
macro_rules! pods {
    ($(
        $(#[$meta:meta])*
        pub struct $pod:ident { $($(#[$field_meta:meta])* $vis:vis $field:ident: $type:ty,)* }
    )*) => {$(
        $(#[$meta])*
        #[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
        #[repr(C, packed)]
        pub struct $pod {
            $($(#[$field_meta])* $vis $field: $type,)*
        }
    )*};
}

pods! {
    pub struct BelPinPod {
        /// Pin name (constid index).
        pub name: i32,
        /// Wire index in the tile's wire array.
        pub wire: i32,
        /// Port direction (PortType as i32).
        pub dir: i32,
    }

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

    pub struct BelPinRefPod {
        /// BEL index within the tile.
        pub bel: i32,
        /// Pin name (constid index).
        pub pin: i32,
    }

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

    pub struct RelTileWireRefPod {
        /// Delta X from the reference tile.
        pub dx: i16,
        /// Delta Y from the reference tile.
        pub dy: i16,
        /// Wire index in the target tile's wire array.
        pub wire: i16,
    }

    /// Wires across tiles that form one logical routing node.
    pub struct NodeShapePod {
        pub tile_wires: RelSlice<RelTileWireRefPod>,
        pub timing_idx: i32,
    }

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
    pub struct RelNodeRefPod {
        /// Relative X-coord, or a special mode value.
        pub dx_mode: i16,
        /// Normally, relative Y-coord.
        pub dy: i16,
        /// Normally, node index in tile (x+dx, y+dy).
        pub wire: u16,
    }

    /// The node references of consecutive wires. Tile shapes can share a chunk.
    pub struct NodeRefChunkPod {
        pub refs: [RelNodeRefPod; Self::WIRES],
    }

    /// The node references of a tile shape, by wire index. Versions 6 and 7 list the references,
    /// and versions 8 and 9 list pointers to chunks. [`ChipDb::node_ref`](super::ChipDb::node_ref) reads both.
    pub struct WireToNodePod {
        offset: i32,
        length: u32,
    }

    /// Per-tile routing shape, mapping wires to nodes.
    pub struct TileRoutingShapePod {
        pub wire_to_node: WireToNodePod,
        pub timing_index: i32,
    }

    pub struct TileInstPod {
        /// Tile name prefix (constid index).
        pub name_prefix: i32,
        /// Index into `ChipInfoPod::tile_types`.
        pub tile_type: i32,
        /// Index into `ChipInfoPod::tile_shapes`.
        pub shape: i32,
        pub extra_data: RelPtr<u8>,
    }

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

    pub struct PackageInfoPod {
        /// Package name (constid index).
        pub name: i32,
        pub pads: RelSlice<PadInfoPod>,
        pub extra_data: RelPtr<u8>,
    }

    /// Four-corner timing value (fast/slow x min/max).
    pub struct TimingValue {
        pub fast_min: i32,
        pub fast_max: i32,
        pub slow_min: i32,
        pub slow_max: i32,
    }

    pub struct PipTimingPod {
        pub int_delay: TimingValue,
        pub in_cap: TimingValue,
        pub out_res: TimingValue,
        pub flags: u32,
    }

    pub struct NodeTimingPod {
        pub cap: TimingValue,
        pub res: TimingValue,
        pub delay: TimingValue,
    }

    pub struct CellPinCombArcPod {
        /// Input pin (constid index).
        pub input: i32,
        pub delay: TimingValue,
    }

    pub struct CellPinRegArcPod {
        /// Clock pin (constid index).
        pub clock: i32,
        pub edge: i32,
        pub setup: TimingValue,
        pub hold: TimingValue,
        pub clk_q: TimingValue,
    }

    /// Cell pin timing data.
    pub struct CellPinTimingPod {
        /// Pin name (constid index).
        pub pin: i32,
        /// Flags (FLAG_CLK = 1).
        pub flags: i32,
        pub comb_arcs: RelSlice<CellPinCombArcPod>,
        pub reg_arcs: RelSlice<CellPinRegArcPod>,
    }

    pub struct CellTimingPod {
        /// Type variant (constid index).
        pub type_variant: i32,
        pub pins: RelSlice<CellPinTimingPod>,
    }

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
    pub struct ConstIdDataPod {
        /// Number of ids the arch compiles in ahead of `bba_ids`.
        pub known_id_count: i32,
        /// ID strings, one RelPtr per constid index.
        pub bba_ids: RelSlice<RelPtr<u8>>,
    }

    /// Root structure, as far as every version has the same layout; the file starts with a
    /// `RelPtr<ChipInfoPod>` at offset 0.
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
    pub struct PartNumberPod {
        pub name: RelPtr<u8>,
        pub package: RelPtr<u8>,
        pub speed_grade: RelPtr<u8>,
        pub device: RelPtr<u8>,
    }

    /// The part of the root structure that only version 9 has, after [`ChipInfoPod`].
    pub struct ChipInfoPartNumbersPod {
        pub part_numbers: RelSlice<PartNumberPod>,
    }

    /// The end of the root structure. Version 9 has [`ChipInfoPartNumbersPod`] in front of it.
    pub struct ChipInfoTailPod {
        pub extra_constids: RelPtr<ConstIdDataPod>,
        pub extra_data: RelPtr<u8>,
    }
}

impl BelDataPod {
    pub const FLAG_GLOBAL: u32 = 0x01;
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

impl BelPinRefPod {
    #[inline]
    pub fn bel(&self) -> i32 {
        self.bel
    }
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
}

impl NodeRefChunkPod {
    pub const WIRES: usize = 16;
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

    #[inline]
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
            FormatVersion::V8 | FormatVersion::V9 => self.chunked_node_ref(wire),
        }
    }

    /// Sound where [`RelSlice::get`] and every chunk pointer are validated.
    #[inline]
    pub(super) fn for_each_ref(
        &self,
        version: FormatVersion,
        limit: Option<usize>,
        mut visit: impl FnMut(usize, &RelNodeRefPod) -> bool,
    ) -> bool {
        match version {
            FormatVersion::V6 | FormatVersion::V7 => {
                let refs = self.refs().get();
                let count = limit.map_or(refs.len(), |n| n.min(refs.len()));
                for (index, node_ref) in refs[..count].iter().enumerate() {
                    if !visit(index, node_ref) {
                        return false;
                    }
                }
            }
            FormatVersion::V8 | FormatVersion::V9 => {
                let chunks = self.chunks().get();
                let mut index = 0usize;
                for chunk in chunks {
                    if limit.is_some_and(|n| index >= n) {
                        break;
                    }
                    let refs = unsafe { &(*chunk.get()).refs };
                    let take = limit.map_or(NodeRefChunkPod::WIRES, |n| {
                        (n - index).min(NodeRefChunkPod::WIRES)
                    });
                    for node_ref in &refs[..take] {
                        if !visit(index, node_ref) {
                            return false;
                        }
                        index += 1;
                    }
                }
            }
        }
        true
    }
}

impl CellPinTimingPod {
    pub const FLAG_CLK: i32 = 1;
}

impl ChipInfoTailPod {
    /// Sound where [`RelSlice::get`] is.
    pub(super) fn constids(&self) -> Option<&ConstIdDataPod> {
        let ids = &self.extra_constids;
        (!ids.is_null()).then(|| unsafe { &*ids.get() })
    }
}
