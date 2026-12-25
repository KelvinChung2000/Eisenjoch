//! Saves and restores placement and routing for incremental place-and-route.
//! [`restore()`] binds the saved cells `Fixed`, so the next placement and routing
//! run skips them.

mod restore;
mod save;
mod types;

pub use restore::{restore, RestoreReport};
pub use save::{build_checkpoint, save};
pub use types::{
    CellPlacement, CellSig, Checkpoint, CheckpointError, DesignFingerprint, NetRoute, NetSig,
    CHECKPOINT_VERSION,
};
