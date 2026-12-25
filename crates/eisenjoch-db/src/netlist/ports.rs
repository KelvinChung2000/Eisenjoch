use crate::common::IdString;

use super::{CellId, NetId, PortType};

/// Netlist-level counterpart of `BelPin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CellPin {
    pub cell: CellId,
    pub port: IdString,
}

impl CellPin {
    pub const INVALID: Self = Self {
        cell: CellId::NONE,
        port: IdString::EMPTY,
    };

    #[inline]
    pub const fn new(cell: CellId, port: IdString) -> Self {
        Self { cell, port }
    }

    #[inline]
    pub const fn is_valid(self) -> bool {
        self.is_connected()
    }

    #[inline]
    pub const fn is_connected(self) -> bool {
        self.cell.is_some() && !self.port.is_empty()
    }
}

#[derive(Clone, Debug)]
pub struct PortData {
    pub(crate) port_type: PortType,
    pub(crate) net: Option<NetId>,
    pub(crate) user_idx: Option<u32>,
}

impl PortData {
    pub(crate) fn new(port_type: PortType) -> Self {
        Self {
            port_type,
            net: None,
            user_idx: None,
        }
    }

    #[inline]
    pub fn is_connected(&self) -> bool {
        self.net.is_some()
    }

    #[inline]
    pub fn net(&self) -> Option<NetId> {
        self.net
    }

    #[inline]
    pub fn port_type(&self) -> PortType {
        self.port_type
    }

    #[inline]
    pub fn user_idx(&self) -> Option<u32> {
        self.user_idx
    }
}
