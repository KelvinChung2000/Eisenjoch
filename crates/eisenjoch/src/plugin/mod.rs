//! Plugin hooks for packing, placement and routing. A [`PluginManager`] holds
//! the active plugin per stage, defaulting to no-ops.

pub mod manager;
pub mod traits;

pub use manager::{PluginContext, PluginError, PluginManager};
pub use traits::{
    DefaultPacker, DefaultPlacerHooks, DefaultRouterHooks, PackerPlugin, PlacerPlugin, RouterPlugin,
};
