use crate::chipdb::BelId;
use crate::common::{IdString, PlaceStrength};
use rustc_hash::FxHashMap;

use super::{CellId, NetId, PortData, PortType, Property, RegionPlug};

pub struct CellInfo {
    pub name: IdString,
    pub cell_type: IdString,
    pub(crate) ports: FxHashMap<IdString, PortData>,
    pub attrs: FxHashMap<IdString, Property>,
    pub params: FxHashMap<IdString, Property>,

    pub bel: Option<BelId>,
    pub bel_strength: PlaceStrength,
    pub(crate) plug: Option<RegionPlug>,

    pub cluster: Option<CellId>,
    pub constr_x: i32,
    pub constr_y: i32,
    pub constr_z: i32,
    pub constr_abs_z: bool,
    pub region: Option<u32>,

    pub alive: bool,
}

impl CellInfo {
    pub fn new(name: IdString, cell_type: IdString) -> Self {
        Self {
            name,
            cell_type,
            ports: FxHashMap::default(),
            attrs: FxHashMap::default(),
            params: FxHashMap::default(),
            bel: None,
            bel_strength: PlaceStrength::None,
            plug: None,
            cluster: None,
            constr_x: 0,
            constr_y: 0,
            constr_z: 0,
            constr_abs_z: false,
            region: None,
            alive: true,
        }
    }

    pub fn add_port(&mut self, name: IdString, port_type: PortType) {
        self.ports
            .entry(name)
            .or_insert_with(|| PortData::new(port_type));
    }

    /// The region plug standing in for a BEL, set only by [`super::CellEditor::set_plug`].
    #[inline]
    pub fn plug(&self) -> Option<&RegionPlug> {
        self.plug.as_ref()
    }

    /// Whether a BEL or a region plug fixes where the cell sits.
    #[inline]
    pub fn is_placed(&self) -> bool {
        self.bel.is_some() || self.plug.is_some()
    }

    #[inline]
    pub fn num_ports(&self) -> usize {
        self.ports.len()
    }

    #[inline]
    pub fn port_net(&self, name: IdString) -> Option<NetId> {
        self.port_data(name).and_then(PortData::net)
    }

    #[inline]
    pub fn port_type(&self, name: IdString) -> Option<PortType> {
        self.port_data(name).map(PortData::port_type)
    }

    #[inline]
    pub fn port_user_idx(&self, name: IdString) -> Option<u32> {
        self.port_data(name).and_then(PortData::user_idx)
    }

    #[inline]
    pub fn ports(&self) -> &FxHashMap<IdString, PortData> {
        &self.ports
    }

    #[inline]
    pub fn port_data(&self, name: IdString) -> Option<&PortData> {
        self.ports.get(&name)
    }
}
