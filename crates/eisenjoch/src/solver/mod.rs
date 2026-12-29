//! Sparse linear algebra and gradient descent shared by the placers.

mod nesterov;
mod system;
mod wa;

pub use nesterov::NesterovSolver;
pub use system::SparseSystemBuilder;
pub use wa::wa_axis_grad;

use std::sync::atomic::{AtomicUsize, Ordering};

static SOLVER_THREADS: AtomicUsize = AtomicUsize::new(8);

pub fn set_solver_threads(n: usize) {
    SOLVER_THREADS.store(n.max(1), Ordering::Relaxed);
}

/// Sequential on wasm: faer's rayon backend needs `atomic-wait`, which has no wasm implementation.
fn par() -> faer::Par {
    match SOLVER_THREADS.load(Ordering::Relaxed) {
        #[cfg(not(target_family = "wasm"))]
        n @ 2.. => faer::Par::rayon(n),
        _ => faer::Par::Seq,
    }
}
