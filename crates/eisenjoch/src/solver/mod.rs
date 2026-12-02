//! Sparse linear algebra, preconditioners, and optimizers shared by the placers.

pub mod cg;
pub mod compressed;
pub mod direct;
pub mod lse;
pub mod optimizer;
pub mod preconditioner;
pub mod sparse_matrix;
pub mod system;
pub mod wa;

pub use cg::solve_cg;
pub use direct::FaerDirectSolver;
pub use optimizer::NesterovSolver;
pub use preconditioner::{AmgPreconditioner, JacobiPreconditioner};
pub use sparse_matrix::SparseMatrix;
pub use system::{Solver, SparseSystemBuilder};

use std::sync::atomic::{AtomicUsize, Ordering};

pub static SOLVER_THREADS: AtomicUsize = AtomicUsize::new(8);

pub fn set_solver_threads(n: usize) {
    SOLVER_THREADS.store(n.max(1), Ordering::Relaxed);
}

pub fn par() -> faer::Par {
    let n = SOLVER_THREADS.load(Ordering::Relaxed);
    if n <= 1 {
        faer::Par::Seq
    } else {
        rayon_par(n)
    }
}

/// faer's rayon backend on `threads` threads, 0 meaning every rayon thread.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn rayon_par(threads: usize) -> faer::Par {
    faer::Par::rayon(threads)
}

/// Sequential: faer's rayon backend needs `atomic-wait`, which has no wasm implementation.
#[cfg(target_family = "wasm")]
pub(crate) fn rayon_par(_threads: usize) -> faer::Par {
    faer::Par::Seq
}
