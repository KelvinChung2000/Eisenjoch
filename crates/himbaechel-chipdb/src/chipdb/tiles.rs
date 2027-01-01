//! Named reads of one wire, one BEL or one tile type.

use super::{BelDataPod, BelId, BelPinPod, BelPinRefPod, ChipDb, PipDataPod, RawRecords, WireId};

impl ChipDb {
    /// The canonical wire of the node behind each pip that drives the node of `wire`. It reads
    /// only this node, for a program that looks at too few nodes to pay for a routing graph.
    pub fn driver_wires(&self, wire: WireId) -> Vec<WireId> {
        let mut drivers = Vec::new();
        self.pips_uphill_cb(wire, |pip| {
            drivers.push(self.canonical_wire(self.pip_src_wire(pip)));
        });
        drivers
    }

    pub fn num_bels_in_tile(&self, tile: i32) -> usize {
        self.tile_type(tile).bels.len()
    }

    /// How many tile wires `tile` has, node members included.
    pub fn num_wires_in_tile(&self, tile: i32) -> usize {
        self.tile_type(tile).wires.len()
    }

    pub fn num_pips_in_tile(&self, tile: i32) -> usize {
        self.tile_type(tile).pips.len()
    }

    /// By tile type index, as [`tile_type_index`](Self::tile_type_index) gives it.
    pub fn bels_of_type(&self, tile_type: i32) -> &[BelDataPod] {
        self.tile_type_by_index(tile_type).bels.get()
    }

    /// The pips inside one tile type, for a model that is the same in each of its tiles. A walk
    /// over the fabric goes through the routing graph.
    pub fn pips_of_type(&self, tile_type: i32) -> &[PipDataPod] {
        self.tile_type_by_index(tile_type).pips.get()
    }

    /// The constant that ties each wire of a tile type, or 0, in wire order.
    pub fn wire_constants_of_type(
        &self,
        tile_type: i32,
    ) -> impl ExactSizeIterator<Item = i32> + '_ {
        let wires = self.tile_type_by_index(tile_type).wires.get().iter();
        wires.map(|wire| wire.const_value)
    }

    /// The constant id of the value that ties `wire`, or 0 for a wire that carries a signal.
    #[inline]
    pub fn wire_constant(&self, wire: WireId) -> i32 {
        self.wire_info(wire).const_value
    }

    /// The BEL pins on the tile wire `wire`, without those on other members of its node.
    pub fn wire_bel_pins(&self, wire: WireId) -> &[BelPinRefPod] {
        self.wire_info(wire).bel_pins.get()
    }

    #[inline]
    pub fn bel_pins(&self, bel: BelId) -> &[BelPinPod] {
        self.bel_info(bel).pins.get()
    }

    /// The constant id of the type of `bel`.
    #[inline]
    pub fn bel_type_id(&self, bel: BelId) -> i32 {
        self.bel_info(bel).bel_type()
    }

    pub fn package_names(&self) -> impl Iterator<Item = &str> {
        let packages = self.chip_info().packages.get().iter();
        packages.filter_map(|package| self.constid_str(package.name))
    }

    pub fn num_tile_shapes(&self) -> usize {
        self.chip_info().tile_shapes.len()
    }

    /// The tile offset from `root` of each wire of its node. Empty unless `root` is the root of
    /// a node over several wires.
    pub fn node_offsets(&self, root: WireId) -> impl Iterator<Item = (i32, i32)> + '_ {
        let shape = self.wire_node_shape(root.tile(), root.index() as usize);
        let members = shape.map_or(&[][..], |shape| shape.tile_wires.get());
        let offsets = members.iter().map(|member| (member.dx, member.dy));
        offsets.map(|(dx, dy)| (dx.into(), dy.into()))
    }
}
