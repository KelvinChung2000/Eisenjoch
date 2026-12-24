//! Netlist data structures for the Eisenjoch FPGA place-and-route tool.

mod cell;
mod cluster;
mod design;
mod editors;
mod hierarchy;
mod indices;
mod net;
mod plug;
mod ports;
mod property;
mod region;

pub use cell::CellInfo;
pub use cluster::Cluster;
pub use design::Design;
pub use editors::{CellEditor, NetEditor};
pub use hierarchy::{HierarchicalCell, HierarchicalNet};
pub use himbaechel_chipdb::netlist::PortType;
pub use indices::{CellId, FlatIndex, NetId, TimingIndex};
pub use net::{NetInfo, PipMap};
pub use plug::{PlugArc, RegionPlug};
pub use ports::{CellPin, PortData};
pub use property::Property;
pub use region::{Rect, RegionConstraint};
