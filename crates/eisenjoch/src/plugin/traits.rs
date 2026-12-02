use crate::chipdb::BelId;

use super::manager::{PluginContext, PluginError};

/// Packer plugin -- transforms netlist cells into arch-specific packed cells.
pub trait PackerPlugin {
    fn pack(&mut self, ctx: &mut PluginContext) -> Result<(), PluginError>;
}

/// Placer plugin -- hooks into the placement flow.
pub trait PlacerPlugin {
    fn pre_place(&mut self, ctx: &mut PluginContext);

    fn post_place(&mut self, ctx: &mut PluginContext);

    /// Whether `bel` is acceptable beyond basic type matching.
    fn check_placement_validity(&self, ctx: &PluginContext, bel: BelId) -> bool;
}

/// Router plugin -- hooks into the routing flow.
pub trait RouterPlugin {
    fn pre_route(&mut self, ctx: &mut PluginContext);

    fn post_route(&mut self, ctx: &mut PluginContext);
}

pub struct DefaultPacker;

impl PackerPlugin for DefaultPacker {
    fn pack(&mut self, _ctx: &mut PluginContext) -> Result<(), PluginError> {
        Ok(())
    }
}

pub struct DefaultPlacerHooks;

impl PlacerPlugin for DefaultPlacerHooks {
    fn pre_place(&mut self, _ctx: &mut PluginContext) {}

    fn post_place(&mut self, _ctx: &mut PluginContext) {}

    fn check_placement_validity(&self, _ctx: &PluginContext, _bel: BelId) -> bool {
        true
    }
}

pub struct DefaultRouterHooks;

impl RouterPlugin for DefaultRouterHooks {
    fn pre_route(&mut self, _ctx: &mut PluginContext) {}

    fn post_route(&mut self, _ctx: &mut PluginContext) {}
}
