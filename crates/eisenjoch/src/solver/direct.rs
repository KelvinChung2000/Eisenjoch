//! Sparse Cholesky (faer LLT with AMD ordering): one symbolic factorization, reused
//! across numeric factorizations.

use faer::linalg::solvers::SolveCore;
use faer::sparse::linalg::solvers::{Llt, SymbolicLlt};
use faer::sparse::{SparseColMat, Triplet};
use faer::Side;

use crate::solver::sparse_matrix::SparseMatrix;

pub struct FaerDirectSolver {
    n: usize,
    expected_offdiag_len: usize,
    symbolic: SymbolicLlt<usize>,
    llt: Option<Llt<usize, f64>>,
}

impl FaerDirectSolver {
    /// `pipe_endpoints` fix the sparsity pattern; the expensive symbolic factorization
    /// happens here, once.
    pub fn new(n: usize, pipe_endpoints: &[(usize, usize)]) -> Self {
        let dummy_off_diag: Vec<(usize, usize, f64)> = pipe_endpoints
            .iter()
            .map(|&(from, to)| {
                let (lo, hi) = if from < to { (from, to) } else { (to, from) };
                (lo, hi, -1.0)
            })
            .collect();
        let triplets = build_upper_triplets(n, None, &dummy_off_diag);
        let mat = SparseColMat::<usize, f64>::try_new_from_triplets(n, n, &triplets)
            .expect("failed to build sparse matrix from pipe endpoints");

        let symbolic = SymbolicLlt::try_new(mat.symbolic(), Side::Upper)
            .expect("symbolic Cholesky factorization failed");

        Self {
            n,
            expected_offdiag_len: pipe_endpoints.len(),
            symbolic,
            llt: None,
        }
    }

    /// Stores the numeric LLT for [`Self::solve_in_place`].
    pub fn factorize_from_sparse_matrix(&mut self, mat: &mut SparseMatrix) {
        debug_assert_eq!(mat.n(), self.n);
        debug_assert_eq!(
            mat.off_diag().len(),
            self.expected_offdiag_len,
            "sparsity pattern changed: expected {} off-diag entries, got {}",
            self.expected_offdiag_len,
            mat.off_diag().len(),
        );

        // Build the full symmetric CSC too, so callers can use `SparseMatrixOpRef`.
        let _ = mat.to_faer_symmetric();

        // faer's LLT with `Side::Upper` reads only the upper triangle.
        let triplets = build_upper_triplets(mat.n(), Some(mat.diag()), mat.off_diag());
        let upper = SparseColMat::<usize, f64>::try_new_from_triplets(mat.n(), mat.n(), &triplets)
            .expect("failed to build sparse matrix");

        self.llt = Some(
            Llt::try_new_with_symbolic(self.symbolic.clone(), upper.as_ref(), Side::Upper)
                .expect("numeric Cholesky factorization failed"),
        );
    }

    /// `x` holds RHS columns on input and solutions on output.
    pub fn solve_in_place(&self, x: faer::MatMut<'_, f64>) {
        self.llt
            .as_ref()
            .expect("solve_in_place called before factorize_from_sparse_matrix")
            .solve_in_place_with_conj(faer::Conj::No, x);
    }

    pub fn solve(
        &mut self,
        diag: &[f64],
        off_diag: &[(usize, usize, f64)],
        rhs: &[f64],
        x: &mut [f64],
    ) {
        debug_assert_eq!(diag.len(), self.n);
        debug_assert_eq!(rhs.len(), self.n);
        debug_assert_eq!(x.len(), self.n);
        debug_assert_eq!(
            off_diag.len(),
            self.expected_offdiag_len,
            "sparsity pattern changed: expected {} off-diag entries, got {}",
            self.expected_offdiag_len,
            off_diag.len(),
        );

        let triplets = build_upper_triplets(self.n, Some(diag), off_diag);
        let mat = SparseColMat::<usize, f64>::try_new_from_triplets(self.n, self.n, &triplets)
            .expect("failed to build sparse matrix");

        self.llt = Some(
            Llt::try_new_with_symbolic(self.symbolic.clone(), mat.as_ref(), Side::Upper)
                .expect("numeric Cholesky factorization failed"),
        );

        x.copy_from_slice(rhs);
        let mut x_mat = faer::MatMut::from_column_major_slice_mut(x, self.n, 1);
        self.solve_in_place(x_mat.as_mut());
    }

    pub fn n(&self) -> usize {
        self.n
    }
}

/// `diag: None` fills dummy values (1 on the diagonal, -1 off it) for symbolic
/// factorization.
fn build_upper_triplets(
    n: usize,
    diag: Option<&[f64]>,
    off_diag: &[(usize, usize, f64)],
) -> Vec<Triplet<usize, usize, f64>> {
    let mut triplets = Vec::with_capacity(n + off_diag.len());

    for i in 0..n {
        let d = diag.map_or(1.0, |v| v[i]);
        triplets.push(Triplet::new(i, i, d));
    }

    for &(lo, hi, val) in off_diag {
        let v = if diag.is_some() { val } else { -1.0 };
        debug_assert!(lo < hi, "off_diag entries must have lo < hi");
        triplets.push(Triplet::new(lo, hi, v));
    }

    triplets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_solver_basic() {
        let mut solver = FaerDirectSolver::new(2, &[(0, 1)]);
        let diag = vec![4.0, 4.0];
        let off_diag = vec![(0, 1, -1.0)];
        let rhs = vec![3.0, 3.0];
        let mut x = vec![0.0, 0.0];
        solver.solve(&diag, &off_diag, &rhs, &mut x);
        assert!((x[0] - 1.0).abs() < 1e-8, "x[0] = {}", x[0]);
        assert!((x[1] - 1.0).abs() < 1e-8, "x[1] = {}", x[1]);
    }

    #[test]
    fn direct_solver_larger() {
        let n = 4;
        let pipes: Vec<(usize, usize)> = (0..n - 1).map(|i| (i, i + 1)).collect();
        let mut solver = FaerDirectSolver::new(n, &pipes);

        let diag = vec![4.0; n];
        let off_diag: Vec<(usize, usize, f64)> = (0..n - 1).map(|i| (i, i + 1, -1.0)).collect();
        let rhs = vec![1.0; n];
        let mut x = vec![0.0; n];

        solver.solve(&diag, &off_diag, &rhs, &mut x);

        for i in 0..n {
            let mut ax_i = diag[i] * x[i];
            for &(lo, hi, val) in &off_diag {
                if lo == i {
                    ax_i += val * x[hi];
                }
                if hi == i {
                    ax_i += val * x[lo];
                }
            }
            assert!(
                (ax_i - rhs[i]).abs() < 1e-8,
                "residual at {}: ax={}, rhs={}",
                i,
                ax_i,
                rhs[i]
            );
        }
    }

    #[test]
    fn direct_solver_multi_rhs() {
        let n = 4;
        let pipes: Vec<(usize, usize)> = (0..n - 1).map(|i| (i, i + 1)).collect();
        let mut solver = FaerDirectSolver::new(n, &pipes);

        let mut mat = SparseMatrix::new(n);
        for i in 0..n {
            mat.set_diag(i, 4.0);
        }
        for i in 0..n - 1 {
            mat.add_entry(i, i + 1, -1.0);
        }

        solver.factorize_from_sparse_matrix(&mut mat);

        let expected = [
            [1.0, 0.0, 2.0, -1.0],
            [0.5, -1.0, 1.5, 0.25],
            [2.0, 3.0, -0.5, 1.0],
        ];
        let mut rhs = vec![0.0; n * expected.len()];

        for (col, sol) in expected.iter().enumerate() {
            for i in 0..n {
                let mut ax_i = 4.0 * sol[i];
                if i > 0 {
                    ax_i += -sol[i - 1];
                }
                if i + 1 < n {
                    ax_i += -sol[i + 1];
                }
                rhs[col * n + i] = ax_i;
            }
        }

        let x = faer::MatMut::from_column_major_slice_mut(&mut rhs, n, expected.len());
        solver.solve_in_place(x);

        for (col, sol) in expected.iter().enumerate() {
            for i in 0..n {
                let got = rhs[col * n + i];
                assert!(
                    (got - sol[i]).abs() < 1e-8,
                    "column {}, row {}: got {}, expected {}",
                    col,
                    i,
                    got,
                    sol[i]
                );
            }
        }
    }
}
