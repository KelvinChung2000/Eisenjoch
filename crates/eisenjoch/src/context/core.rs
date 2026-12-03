use crate::chipdb::ChipDb;
use crate::common::{IdString, IdStringPool, IntoIdString};
use crate::netlist::Property;
use crate::netlist::{CellId, CellPin, Design, NetId};
use rustc_hash::FxHashMap;

use super::views::{
    Bel, BelPin, BelPinView, Cell, CellPinView, ChipView, IdStringView, Net, Pip, PlacementView,
    Wire,
};
use super::Context;

impl Context {
    #[inline]
    pub fn id(&self, s: impl IntoIdString) -> IdString {
        s.into_id(&self.id_pool)
    }

    /// `"<unknown>"` for an out-of-range index.
    #[inline]
    pub fn name_of(&self, id: IdString) -> &str {
        self.id_pool.lookup(id).unwrap_or("<unknown>")
    }

    #[inline]
    pub fn chipdb(&self) -> &ChipDb {
        &self.chipdb
    }

    pub fn chip_view(&self) -> ChipView<'_> {
        ChipView {
            chipdb: &self.chipdb,
            id_pool: &self.id_pool,
        }
    }

    pub fn placement_view(&self) -> PlacementView<'_> {
        PlacementView {
            chipdb: &self.chipdb,
            bel_to_cell: &self.bel_to_cell,
        }
    }

    /// Split borrow: returns mutable design + immutable chipdb + immutable id pool.
    pub fn packer_parts(&mut self) -> (&mut Design, &ChipDb, &IdStringPool) {
        (&mut self.design, &self.chipdb, &self.id_pool)
    }

    #[inline]
    pub fn rng(&self) -> &super::DeterministicRng {
        &self.rng
    }

    #[inline]
    pub fn rng_mut(&mut self) -> &mut super::DeterministicRng {
        &mut self.rng
    }

    #[inline]
    pub fn reseed_rng(&mut self, seed: u64) {
        self.rng = super::DeterministicRng::new(seed);
    }

    #[inline]
    pub fn settings(&self) -> &FxHashMap<IdString, Property> {
        &self.settings
    }

    #[inline]
    pub fn settings_mut(&mut self) -> &mut FxHashMap<IdString, Property> {
        &mut self.settings
    }

    #[inline]
    pub fn id_ref(&self, id: IdString) -> IdStringView<'_> {
        IdStringView::new(self, id)
    }

    #[inline]
    pub fn bel(&self, bel: crate::chipdb::BelId) -> Bel<'_> {
        Bel::new(self, bel)
    }

    #[inline]
    pub fn bel_pin(&self, pin: BelPin) -> BelPinView<'_> {
        pin.view(self)
    }

    #[inline]
    pub fn bels(&self) -> impl Iterator<Item = Bel<'_>> {
        self.chipdb.bels().map(|bel| self.bel(bel))
    }

    #[inline]
    pub fn wire(&self, wire: crate::chipdb::WireId) -> Wire<'_> {
        Wire::new(self, wire)
    }

    #[inline]
    pub fn wires(&self) -> impl Iterator<Item = Wire<'_>> + '_ {
        self.chipdb.wires().map(|wire| self.wire(wire))
    }

    #[inline]
    pub fn pip(&self, pip: crate::chipdb::PipId) -> Pip<'_> {
        Pip::new(self, pip)
    }

    #[inline]
    pub fn pips(&self) -> impl Iterator<Item = Pip<'_>> + '_ {
        self.chipdb.pips().map(|pip| self.pip(pip))
    }

    #[inline]
    pub fn net(&self, net_idx: NetId) -> Net<'_> {
        Net::new(self, net_idx)
    }

    #[inline]
    pub fn nets(&self) -> impl Iterator<Item = Net<'_>> {
        self.design
            .iter_net_indices()
            .map(|net_idx| self.net(net_idx))
    }

    #[inline]
    pub fn net_by_name(&self, net_name: IdString) -> Option<Net<'_>> {
        self.design
            .net_by_name(net_name)
            .map(|net_idx| self.net(net_idx))
    }

    #[inline]
    pub fn cell(&self, cell_idx: CellId) -> Cell<'_> {
        Cell::new(self, cell_idx)
    }

    #[inline]
    pub fn cell_pin(&self, pin: CellPin) -> CellPinView<'_> {
        CellPinView::new(self, pin)
    }

    #[inline]
    pub fn cells(&self) -> impl Iterator<Item = Cell<'_>> {
        self.design
            .iter_cell_indices()
            .map(|cell_idx| self.cell(cell_idx))
    }

    #[inline]
    pub fn cell_by_name(&self, cell_name: IdString) -> Option<Cell<'_>> {
        self.design
            .cell_by_name(cell_name)
            .map(|cell_idx| self.cell(cell_idx))
    }

    pub fn utilization_report(&self) -> crate::metrics::UtilizationReport {
        crate::metrics::utilization_report(self)
    }

    /// Compute spatial placement density using a sliding window.
    pub fn placement_density(&self, window: i32) -> crate::metrics::DensityReport {
        crate::metrics::placement_density(self, window)
    }

    /// Estimate routing congestion using edge-based demand.
    pub fn estimate_congestion(&self, threshold: f64) -> crate::metrics::CongestionReport {
        crate::metrics::estimate_congestion(self, threshold)
    }

    pub fn bel_pin_wire(&self, bp: BelPin) -> Option<Wire<'_>> {
        let port_name = self.name_of(bp.port());
        // Compare constids, not names: the legalizer calls this millions of times.
        let want = self.chipdb.constid_for_name(port_name)?;
        self.bel_pin_wire_canon(bp.bel(), want)
    }

    /// [`Context::bel_pin_wire`] for a port already resolved by [`ChipDb::constid_for_name`].
    /// A logical LUT on a Himbächel xilinx xN5LUT drives O6, which resolves to the O5 pin.
    #[inline]
    pub fn bel_pin_wire_canon(&self, bel: crate::chipdb::BelId, want: i32) -> Option<Wire<'_>> {
        self.find_bel_pin_wire(bel, want)
            .or_else(|| self.lut5_o6_wire(bel, want))
    }

    fn lut5_o6_wire(&self, bel: crate::chipdb::BelId, want: i32) -> Option<Wire<'_>> {
        let is_lut5_o6 = self.chipdb.uarch() == super::XILINX_UARCH
            && self.chipdb.constid_for_name("O6") == Some(want)
            && self.chipdb.bel_type(bel) == super::xc7_lut::LUT_CELL_TYPE;
        is_lut5_o6
            .then(|| {
                let o5 = self
                    .chipdb
                    .constid_for_name("O5")
                    .expect("a Himbächel xilinx chipdb names the O5 pin");
                self.find_bel_pin_wire(bel, o5)
            })
            .flatten()
    }

    fn find_bel_pin_wire(&self, bel: crate::chipdb::BelId, want: i32) -> Option<Wire<'_>> {
        let bel_info = self.chipdb.bel_info(bel);
        bel_info.pins.get().iter().find_map(|pin| {
            let (name_constid, wire_idx, _dir) = self.chipdb.bel_pin_fields(pin);
            (self.chipdb.constid_canon(name_constid) == want).then(|| {
                let wire = crate::chipdb::WireId::new(bel.tile(), wire_idx);
                Wire::new(self, self.chipdb.canonical_wire(wire))
            })
        })
    }
}
