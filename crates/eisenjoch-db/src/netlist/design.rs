use crate::common::IdString;
use rustc_hash::FxHashMap;

use super::slots::Slots;
use super::{CellEditor, CellId, CellInfo, Cluster, NetEditor, NetId, NetInfo, RegionConstraint};

#[derive(Default)]
pub struct Design {
    cells: Slots<CellId, CellInfo>,
    nets: Slots<NetId, NetInfo>,

    pub clusters: FxHashMap<CellId, Cluster>,

    pub top_module: IdString,

    pub regions: Vec<RegionConstraint>,

    /// User SDC text that static timing analysis reads after the clocks of constrained nets.
    pub sdc: String,
}

impl Design {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.num_cells() == 0 && self.num_nets() == 0
    }

    pub fn add_cell(&mut self, name: IdString, cell_type: IdString) -> CellId {
        self.cells.insert(name, CellInfo::new(name, cell_type))
    }

    #[inline]
    pub fn num_cells(&self) -> usize {
        self.cells.len()
    }

    #[inline]
    pub fn iter_alive_cells(&self) -> impl Iterator<Item = (CellId, &CellInfo)> + '_ {
        self.cells.iter().filter(|(_, cell)| cell.alive)
    }

    #[inline]
    pub fn iter_cell_indices(&self) -> impl Iterator<Item = CellId> + '_ {
        self.cells.iter().map(|(cell, _)| cell)
    }

    #[inline]
    pub fn cell(&self, idx: CellId) -> &CellInfo {
        self.cells.get(idx)
    }

    #[inline]
    pub fn cell_mut(&mut self, idx: CellId) -> &mut CellInfo {
        self.cells.get_mut(idx)
    }

    pub fn cell_edit(&mut self, idx: CellId) -> CellEditor<'_> {
        CellEditor::new(self.cell_mut(idx))
    }

    pub fn cell_by_name(&self, name: IdString) -> Option<CellId> {
        self.cells.by_name(name)
    }

    pub fn remove_cell(&mut self, name: IdString) {
        self.cells.remove(name);
    }

    pub fn add_net(&mut self, name: IdString) -> NetId {
        self.nets.insert(name, NetInfo::new(name))
    }

    #[inline]
    pub fn num_nets(&self) -> usize {
        self.nets.len()
    }

    #[inline]
    pub fn iter_alive_nets(&self) -> impl Iterator<Item = (NetId, &NetInfo)> + '_ {
        self.nets.iter().filter(|(_, net)| net.alive)
    }

    #[inline]
    pub fn iter_net_indices(&self) -> impl Iterator<Item = NetId> + '_ {
        self.nets.iter().map(|(net, _)| net)
    }

    #[inline]
    pub fn net(&self, idx: NetId) -> &NetInfo {
        self.nets.get(idx)
    }

    #[inline]
    pub(crate) fn net_mut(&mut self, idx: NetId) -> &mut NetInfo {
        self.nets.get_mut(idx)
    }

    pub fn net_edit(&mut self, idx: NetId) -> NetEditor<'_> {
        NetEditor::new(self.net_mut(idx))
    }

    pub fn net_by_name(&self, name: IdString) -> Option<NetId> {
        self.nets.by_name(name)
    }

    pub(crate) fn rename_net(&mut self, net_idx: NetId, new_name: IdString) {
        let old_name = self.net(net_idx).name;
        if old_name != new_name {
            self.nets.rename(net_idx, old_name, new_name);
            self.net_mut(net_idx).name = new_name;
        }
    }

    pub fn remove_net(&mut self, name: IdString) {
        self.nets.remove(name);
    }

    pub fn add_region(&mut self, name: IdString) -> u32 {
        let idx = self.regions.len() as u32;
        self.regions.push(RegionConstraint::new(name));
        idx
    }

    pub fn region(&self, idx: u32) -> &RegionConstraint {
        &self.regions[idx as usize]
    }

    pub fn region_mut(&mut self, idx: u32) -> &mut RegionConstraint {
        &mut self.regions[idx as usize]
    }

    pub fn region_by_name(&self, name: IdString) -> Option<u32> {
        self.regions
            .iter()
            .position(|r| r.name == name)
            .map(|i| i as u32)
    }
}
