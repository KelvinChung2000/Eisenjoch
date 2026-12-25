//! Ax = b builder for quadratic placement.

use dyn_stack::{MemBuffer, MemStack};
use faer::matrix_free::conjugate_gradient::{
    conjugate_gradient, conjugate_gradient_scratch, CgError, CgParams,
};
use faer::sparse::{SparseColMat, Triplet};

/// A diagonal entry no larger than this leaves its row unscaled.
const MIN_PIVOT: f64 = 1e-12;

pub struct SparseSystemBuilder {
    n: usize,
    diag: Vec<f64>,
    /// Upper triangle only (row < col); the matrix is symmetric.
    off_diag: Vec<(usize, usize, f64)>,
    rhs: Vec<f64>,
}

impl SparseSystemBuilder {
    pub fn new(n: usize) -> Self {
        Self {
            n,
            diag: vec![0.0; n],
            off_diag: Vec::new(),
            rhs: vec![0.0; n],
        }
    }

    /// Adds weight to `A[i,i]` and `A[j,j]`, and -weight to `A[i,j]` and `A[j,i]`.
    pub fn add_connection(&mut self, i: usize, j: usize, weight: f64) {
        debug_assert!(i < self.n && j < self.n);
        if i == j {
            return;
        }
        self.diag[i] += weight;
        self.diag[j] += weight;
        let (lo, hi) = if i < j { (i, j) } else { (j, i) };
        self.off_diag.push((lo, hi, -weight));
    }

    /// Adds weight to `A[i,i]` and weight·pos to `rhs[i]`.
    pub fn add_anchor(&mut self, i: usize, pos: f64, weight: f64) {
        debug_assert!(i < self.n);
        self.diag[i] += weight;
        self.rhs[i] += weight * pos;
    }

    /// Jacobi-preconditioned CG; returns the iteration count.
    pub fn solve(&self, x: &mut [f64], tol: f64, max_iters: usize) -> usize {
        debug_assert_eq!(x.len(), self.n);
        if self.n == 0 {
            return 0;
        }

        let matrix = self.symmetric_matrix();
        let inverse_diagonal = faer::Col::from_fn(self.n, |i| match self.diag[i] {
            d if d.abs() > MIN_PIVOT => 1.0 / d,
            _ => 1.0,
        });
        let preconditioner = inverse_diagonal.as_diagonal();
        let operator = matrix.as_ref();
        let par = super::par();
        let mut buffer =
            MemBuffer::new(conjugate_gradient_scratch(preconditioner, operator, 1, par));
        let result = conjugate_gradient(
            faer::MatMut::from_column_major_slice_mut(x, self.n, 1),
            preconditioner,
            operator,
            faer::MatRef::from_column_major_slice(&self.rhs, self.n, 1),
            CgParams {
                rel_tolerance: tol,
                max_iters,
                ..Default::default()
            },
            |_| {},
            par,
            MemStack::new(&mut buffer),
        );
        match result {
            Ok(info) => info.iter_count,
            Err(CgError::NoConvergence { .. }) => max_iters,
            Err(
                error @ (CgError::NonPositiveDefiniteOperator
                | CgError::NonPositiveDefinitePreconditioner),
            ) => {
                log::info!("CG ERROR: {error:?} detected!");
                0
            }
        }
    }

    fn symmetric_matrix(&self) -> SparseColMat<usize, f64> {
        let mut triplets = Vec::with_capacity(self.n + 2 * self.off_diag.len());
        triplets.extend(
            self.diag
                .iter()
                .enumerate()
                .map(|(i, &d)| Triplet::new(i, i, d)),
        );
        for &(lo, hi, value) in &self.off_diag {
            triplets.push(Triplet::new(lo, hi, value));
            triplets.push(Triplet::new(hi, lo, value));
        }
        SparseColMat::try_new_from_triplets(self.n, self.n, &triplets)
            .expect("every entry lies inside the matrix")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[test]
    fn a_connection_stamps_the_upper_triangle() {
        let mut sys = SparseSystemBuilder::new(3);
        sys.add_connection(2, 0, 5.0);
        assert_eq!(sys.diag, [5.0, 0.0, 5.0]);
        assert_eq!(sys.off_diag, [(0, 2, -5.0)]);
        assert_eq!(sys.rhs, [0.0; 3]);
    }

    #[test]
    fn a_self_connection_stamps_nothing() {
        let mut sys = SparseSystemBuilder::new(2);
        sys.add_connection(1, 1, 3.0);
        assert_eq!(sys.diag, [0.0, 0.0]);
        assert!(sys.off_diag.is_empty());
    }

    #[test]
    fn an_anchor_stamps_the_diagonal_and_the_right_hand_side() {
        let mut sys = SparseSystemBuilder::new(2);
        sys.add_anchor(0, 3.0, 2.0);
        assert_eq!(sys.diag, [2.0, 0.0]);
        assert_eq!(sys.rhs, [6.0, 0.0]);
    }

    #[rstest]
    #[case::empty(&[], &[], &[], &[], 0)]
    #[case::single_variable(&[4.0], &[], &[12.0], &[3.0], 1)]
    #[case::identity(&[1.0, 1.0, 1.0], &[], &[2.0, 5.0, -1.0], &[2.0, 5.0, -1.0], 3)]
    #[case::diagonal(&[2.0, 3.0, 5.0], &[], &[4.0, 9.0, 25.0], &[2.0, 3.0, 5.0], 3)]
    #[case::diagonally_dominant(&[10.0, 10.0], &[(0, 1, -1.0)], &[9.0, 9.0], &[1.0, 1.0], 2)]
    #[case::two_anchored(&[2.0, 2.0], &[(0, 1, -1.0)], &[0.0, 10.0], &[10.0 / 3.0, 20.0 / 3.0], 10)]
    fn solve_reaches_the_solution(
        #[case] diag: &[f64],
        #[case] off_diag: &[(usize, usize, f64)],
        #[case] rhs: &[f64],
        #[case] expected: &[f64],
        #[case] max_expected_iters: usize,
    ) {
        let sys = SparseSystemBuilder {
            n: diag.len(),
            diag: diag.to_vec(),
            off_diag: off_diag.to_vec(),
            rhs: rhs.to_vec(),
        };
        let mut x = vec![0.0; diag.len()];
        let iters = sys.solve(&mut x, 1e-10, 100);
        assert!(iters <= max_expected_iters, "took {iters} iterations");
        for (got, want) in x.iter().zip(expected) {
            assert!((got - want).abs() < 1e-6, "{x:?} is not {expected:?}");
        }
    }
}
