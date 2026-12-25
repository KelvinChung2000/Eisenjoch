//! The hook that lets a caller replace the built-in packer.

use crate::chipdb::ChipDb;
use crate::common::{IdString, IdStringPool};
use crate::netlist::Design;

#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    #[error("Plugin error: {0}")]
    Generic(String),
}

/// Transforms netlist cells into arch-specific packed cells.
pub trait PackerPlugin {
    fn pack(&mut self, ctx: &mut PluginContext) -> Result<(), PluginError>;
}

/// The only window plugins get onto the design and chipdb, kept small so a
/// native plugin ABI stays stable.
pub struct PluginContext<'a> {
    pub(crate) design: &'a mut Design,
    pub(crate) chipdb: &'a ChipDb,
    pub(crate) id_pool: &'a IdStringPool,
}

impl PluginContext<'_> {
    pub fn design(&self) -> &Design {
        self.design
    }

    pub fn design_mut(&mut self) -> &mut Design {
        self.design
    }

    pub fn chipdb(&self) -> &ChipDb {
        self.chipdb
    }

    pub fn id(&self, s: &str) -> IdString {
        self.id_pool.intern(s)
    }

    /// `None` when the handle is out of range.
    pub fn name_of(&self, id: IdString) -> Option<&str> {
        self.id_pool.lookup(id)
    }
}
