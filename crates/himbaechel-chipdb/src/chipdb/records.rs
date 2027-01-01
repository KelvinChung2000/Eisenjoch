//! The records of the chip database as the file stores them.

use super::{
    chip, BelDataPod, BelId, ChipDb, ChipInfoPod, ChipInfoTailPod, NodeShapePod, PipDataPod, PipId,
    RelNodeRefPod, TileInstPod, TileRoutingShapePod, TileTypePod, TileWireDataPod, WireId,
};

/// Reads the records of a [`ChipDb`]. The place-and-route engine cannot import this trait, so its
/// methods there are those of [`ChipDb`] and of the routing graph.
pub trait RawRecords {
    fn chip_info(&self) -> &ChipInfoPod;

    /// The fields of the root structure whose position depends on the format version.
    fn chip_info_tail(&self) -> &ChipInfoTailPod;

    fn tile_type(&self, tile: i32) -> &TileTypePod;

    fn bel_info(&self, bel: BelId) -> &BelDataPod;

    fn wire_info(&self, wire: WireId) -> &TileWireDataPod;

    fn pip_info(&self, pip: PipId) -> &PipDataPod;

    fn rel_tile(&self, base: i32, dx: i32, dy: i32) -> i32;

    fn tile_shape(&self, tile: i32) -> &TileRoutingShapePod;

    /// The entry of `wire` in its tile's routing shape. `None` for a wire past the end of the
    /// shape, which belongs to no node.
    fn node_ref(&self, wire: WireId) -> Option<&RelNodeRefPod>;

    /// Calls `visit` for each wire of `tile` that has an entry in its routing shape, in wire order.
    /// Wires past the last visited index are tile-local.
    fn tile_node_refs_cb(&self, tile: i32, visit: impl FnMut(i32, &RelNodeRefPod));

    fn node_shape(&self, index: u32) -> &NodeShapePod;

    /// Call `f` for every pip driven by `wire`'s node, from whichever of its
    /// tiles the pip sits in.
    fn pips_downhill_cb<F: FnMut(PipId)>(&self, wire: WireId, f: F);

    /// Call `f` for every pip driving `wire`'s node, from whichever of its
    /// tiles the pip sits in.
    fn pips_uphill_cb<F: FnMut(PipId)>(&self, wire: WireId, f: F);

    fn tile_inst(&self, tile: i32) -> &TileInstPod;

    /// By tile type index, not tile instance index.
    fn tile_type_by_index(&self, tt_idx: i32) -> &TileTypePod;

    /// If wire `wire_idx` in `tile` is a routing node root, return its NodeShapePod.
    fn wire_node_shape(&self, tile: i32, wire_idx: usize) -> Option<&NodeShapePod>;

    /// The index of the shape that a root entry names. Matches C++
    /// `uint16_t(dy) | (uint32_t(wire) << 16)`.
    fn node_shape_idx(node_ref: &RelNodeRefPod) -> u32;

    /// The root of the node of `wire`, whose own reference `node_ref` leads there.
    fn member_root(&self, wire: WireId, node_ref: &RelNodeRefPod) -> WireId;
}

impl RawRecords for ChipDb {
    #[inline]
    fn chip_info(&self) -> &ChipInfoPod {
        unsafe { &*self.chip_info }
    }

    fn chip_info_tail(&self) -> &ChipInfoTailPod {
        unsafe { &*chip::tail(self.chip_info, self.version) }
    }

    #[inline]
    fn tile_type(&self, tile: i32) -> &TileTypePod {
        self.tile_type_checked(tile)
            .expect("tile_type: tile index out of bounds")
    }

    #[inline]
    fn bel_info(&self, bel: BelId) -> &BelDataPod {
        self.bel_info_checked(bel)
            .expect("bel_info: BEL index out of bounds")
    }

    #[inline]
    fn wire_info(&self, wire: WireId) -> &TileWireDataPod {
        self.wire_info_checked(wire)
            .expect("wire_info: wire index out of bounds")
    }

    #[inline]
    fn pip_info(&self, pip: PipId) -> &PipDataPod {
        self.pip_info_checked(pip)
            .expect("pip_info: pip index out of bounds")
    }

    #[inline]
    fn rel_tile(&self, base: i32, dx: i32, dy: i32) -> i32 {
        let w = self.width();
        if dx == i32::from(RelNodeRefPod::MODE_ROW_CONST) {
            (base / w) * w
        } else if dx == i32::from(RelNodeRefPod::MODE_GLB_CONST) {
            0
        } else {
            base + dx + dy * w
        }
    }

    #[inline]
    fn tile_shape(&self, tile: i32) -> &TileRoutingShapePod {
        let shape_idx = self.tile_shape_index(tile);
        &self.chip_info().tile_shapes.get()[shape_idx as usize]
    }

    #[inline]
    fn node_ref(&self, wire: WireId) -> Option<&RelNodeRefPod> {
        let shape = self.tile_shape(wire.tile());
        let index = wire.index() as usize;
        shape.wire_to_node.node_ref(self.version, index)
    }

    #[inline]
    fn tile_node_refs_cb(&self, tile: i32, mut visit: impl FnMut(i32, &RelNodeRefPod)) {
        let count = self.tile_type(tile).wires.len();
        let shape = self.tile_shape(tile);
        shape
            .wire_to_node
            .for_each_ref(self.version, Some(count), |index, node_ref| {
                visit(index as i32, node_ref);
                true
            });
    }

    #[inline]
    fn node_shape(&self, index: u32) -> &NodeShapePod {
        &self.chip_info().node_shapes.get()[index as usize]
    }

    #[inline]
    fn pips_downhill_cb<F: FnMut(PipId)>(&self, wire: WireId, mut f: F) {
        self.node_members_cb(wire, |member| {
            for &pip_idx in self.wire_info(member).pips_downhill.get() {
                f(PipId::new(member.tile(), pip_idx));
            }
        });
    }

    #[inline]
    fn pips_uphill_cb<F: FnMut(PipId)>(&self, wire: WireId, mut f: F) {
        self.node_members_cb(wire, |member| {
            for &pip_idx in self.wire_info(member).pips_uphill.get() {
                f(PipId::new(member.tile(), pip_idx));
            }
        });
    }

    #[inline]
    fn tile_inst(&self, tile: i32) -> &TileInstPod {
        self.tile_inst_checked(tile)
            .expect("tile_inst: tile index out of bounds")
    }

    fn tile_type_by_index(&self, tt_idx: i32) -> &TileTypePod {
        &self.chip_info().tile_types.get()[tt_idx as usize]
    }

    fn wire_node_shape(&self, tile: i32, wire_idx: usize) -> Option<&NodeShapePod> {
        let node_ref = self
            .node_ref(WireId::new(tile, wire_idx as i32))
            .filter(|node_ref| node_ref.dx_mode == RelNodeRefPod::MODE_IS_ROOT)?;
        Some(self.node_shape(Self::node_shape_idx(node_ref)))
    }

    #[inline]
    fn node_shape_idx(node_ref: &RelNodeRefPod) -> u32 {
        u32::from(node_ref.dy as u16) | (u32::from(node_ref.wire) << 16)
    }

    #[inline]
    fn member_root(&self, wire: WireId, node_ref: &RelNodeRefPod) -> WireId {
        let (dx, dy) = (i32::from(node_ref.dx_mode), i32::from(node_ref.dy));
        WireId::new(self.rel_tile(wire.tile(), dx, dy), i32::from(node_ref.wire))
    }
}
