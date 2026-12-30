use std::sync::Arc;

use rustc_hash::FxHashMap;

use super::device::Device;
use super::views::{Bel, BelPin, Cell, Net, Pip, Wire};
use super::{Context, DeterministicRng};
use crate::chipdb::{BelId, ChipDb, PipId, WireId};
use crate::common::{IdString, IntoIdString};
use crate::metrics;
use crate::netlist::{CellId, CellPin, NetId, Property};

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

    #[inline]
    pub(crate) fn device(&self) -> &Device {
        &self.device
    }

    /// [`Context::device`] for a caller that changes the design meanwhile.
    pub(crate) fn device_handle(&self) -> Arc<Device> {
        Arc::clone(&self.device)
    }

    #[inline]
    pub fn rng_mut(&mut self) -> &mut DeterministicRng {
        &mut self.rng
    }

    #[inline]
    pub fn reseed_rng(&mut self, seed: u64) {
        self.rng = DeterministicRng::new(seed);
    }

    #[inline]
    pub fn settings_mut(&mut self) -> &mut FxHashMap<IdString, Property> {
        &mut self.settings
    }

    #[inline]
    pub fn bel(&self, bel: BelId) -> Bel<'_> {
        Bel::new(self, bel)
    }

    #[inline]
    pub fn bels(&self) -> impl Iterator<Item = Bel<'_>> {
        self.chipdb.bels().map(|bel| self.bel(bel))
    }

    #[inline]
    pub fn wire(&self, wire: WireId) -> Wire<'_> {
        Wire::new(self, wire)
    }

    #[inline]
    pub fn wires(&self) -> impl Iterator<Item = Wire<'_>> + '_ {
        self.chipdb.wires().map(|wire| self.wire(wire))
    }

    #[inline]
    pub fn pip(&self, pip: PipId) -> Pip<'_> {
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
    pub fn cell(&self, cell_idx: CellId) -> Cell<'_> {
        Cell::new(self, cell_idx)
    }

    /// `pin` as `<cell>.<port>`.
    pub(crate) fn pin_name(&self, pin: CellPin) -> String {
        format!("{}.{}", self.cell(pin.cell).name(), self.name_of(pin.port))
    }

    #[inline]
    pub fn cells(&self) -> impl Iterator<Item = Cell<'_>> {
        self.design
            .iter_cell_indices()
            .map(|cell_idx| self.cell(cell_idx))
    }

    pub fn utilization_report(&self) -> metrics::UtilizationReport {
        metrics::utilization_report(self)
    }

    /// Compute spatial placement density using a sliding window.
    pub fn placement_density(&self, window: i32) -> metrics::DensityReport {
        metrics::placement_density(self, window)
    }

    /// Estimate routing congestion using edge-based demand.
    pub fn estimate_congestion(&self, threshold: f64) -> metrics::CongestionReport {
        metrics::estimate_congestion(self, threshold)
    }

    /// Matches the pin by constid, not by name: the legaliser calls this millions of times.
    pub fn bel_pin_wire(&self, bp: BelPin) -> Option<Wire<'_>> {
        let want = self.chipdb.constid_for_name(self.name_of(bp.port()))?;
        self.bel_pin_wire_canon(bp.bel(), want)
    }

    /// [`Context::bel_pin_wire`] for a port already resolved by `ChipDb::constid_for_name`.
    /// A logical LUT on a narrow half drives the full output, which resolves to the lower one.
    #[inline]
    pub fn bel_pin_wire_canon(&self, bel: BelId, want: i32) -> Option<Wire<'_>> {
        self.find_bel_pin_wire(bel, want)
            .or_else(|| self.lower_output_wire(bel, want))
    }

    fn lower_output_wire(&self, bel: BelId, want: i32) -> Option<Wire<'_>> {
        let lut = self.device.lut_bel(&self.chipdb, bel)?;
        let ports = self.device.ports_of(lut);
        let lower = ports
            .lower_output()
            .filter(|_| lut.is_narrow() && ports.output().index() == want)?;
        self.find_bel_pin_wire(bel, lower.index())
    }

    fn find_bel_pin_wire(&self, bel: BelId, want: i32) -> Option<Wire<'_>> {
        let bel_info = self.chipdb.bel_info(bel);
        bel_info.pins.get().iter().find_map(|pin| {
            let (name_constid, wire_idx, _dir) = self.chipdb.bel_pin_fields(pin);
            (self.chipdb.constid_canon(name_constid) == want).then(|| {
                let wire = WireId::new(bel.tile(), wire_idx);
                Wire::new(self, self.chipdb.canonical_wire(wire))
            })
        })
    }
}
