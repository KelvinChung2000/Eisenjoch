use std::path::Path;

use crate::chipdb::ChipDb;
use crate::common::{IdString, IdStringPool};
use crate::netlist::Design;

use super::traits::{
    DefaultPacker, DefaultPlacerHooks, DefaultRouterHooks, PackerPlugin, PlacerPlugin, RouterPlugin,
};

#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    #[error("Plugin error: {0}")]
    Generic(String),

    #[error("Plugin load error: {0}")]
    LoadError(String),

    #[error("Plugin not found: {0}")]
    NotFound(String),
}

/// The only window plugins get onto the design and chipdb, kept small so a
/// native plugin ABI stays stable.
pub struct PluginContext<'a> {
    design: &'a mut Design,
    chipdb: &'a ChipDb,
    id_pool: &'a IdStringPool,
}

impl<'a> PluginContext<'a> {
    pub fn new(design: &'a mut Design, chipdb: &'a ChipDb, id_pool: &'a IdStringPool) -> Self {
        Self {
            design,
            chipdb,
            id_pool,
        }
    }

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

/// The active packer, placer and router plugins; no-ops by default.
pub struct PluginManager {
    packer: Box<dyn PackerPlugin>,
    placer: Box<dyn PlacerPlugin>,
    router: Box<dyn RouterPlugin>,
}

impl Default for PluginManager {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginManager {
    pub fn new() -> Self {
        Self {
            packer: Box::new(DefaultPacker),
            placer: Box::new(DefaultPlacerHooks),
            router: Box::new(DefaultRouterHooks),
        }
    }

    /// Unimplemented: always returns [`PluginError::LoadError`].
    pub fn load_packer(&mut self, _path: &Path) -> Result<(), PluginError> {
        Err(PluginError::LoadError(
            "Native plugin loading not yet implemented".into(),
        ))
    }

    /// Unimplemented: always returns [`PluginError::LoadError`].
    pub fn load_placer(&mut self, _path: &Path) -> Result<(), PluginError> {
        Err(PluginError::LoadError(
            "Native plugin loading not yet implemented".into(),
        ))
    }

    /// Unimplemented: always returns [`PluginError::LoadError`].
    pub fn load_router(&mut self, _path: &Path) -> Result<(), PluginError> {
        Err(PluginError::LoadError(
            "Native plugin loading not yet implemented".into(),
        ))
    }

    pub fn set_packer(&mut self, packer: Box<dyn PackerPlugin>) {
        self.packer = packer;
    }

    pub fn set_placer(&mut self, placer: Box<dyn PlacerPlugin>) {
        self.placer = placer;
    }

    pub fn set_router(&mut self, router: Box<dyn RouterPlugin>) {
        self.router = router;
    }

    pub fn packer(&self) -> &dyn PackerPlugin {
        self.packer.as_ref()
    }

    pub fn packer_mut(&mut self) -> &mut dyn PackerPlugin {
        self.packer.as_mut()
    }

    pub fn placer(&self) -> &dyn PlacerPlugin {
        self.placer.as_ref()
    }

    pub fn placer_mut(&mut self) -> &mut dyn PlacerPlugin {
        self.placer.as_mut()
    }

    pub fn router(&self) -> &dyn RouterPlugin {
        self.router.as_ref()
    }

    pub fn router_mut(&mut self) -> &mut dyn RouterPlugin {
        self.router.as_mut()
    }
}
