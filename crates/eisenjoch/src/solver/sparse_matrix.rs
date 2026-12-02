//! Symmetric sparse matrix stored as diagonal plus upper triangle, with a lazily
//! cached faer CSC.

use dyn_stack::{MemStack, StackReq};
use faer::sparse::{SparseColMat, Triplet};

pub struct SparseMatrix {
    n: usize,
    diag: Vec<f64>,
    off_diag: Vec<(usize, usize, f64)>, // upper triangle (lo < hi)
    /// Invalidated by every modification.
    cached_csc: Option<SparseColMat<usize, f64>>,
}

impl SparseMatrix {
    pub fn new(n: usize) -> Self {
        Self {
            n,
            diag: vec![0.0; n],
            off_diag: Vec::new(),
            cached_csc: None,
        }
    }

    pub fn n(&self) -> usize {
        self.n
    }

    pub fn diag(&self) -> &[f64] {
        &self.diag
    }

    pub fn diag_mut(&mut self) -> &mut [f64] {
        self.cached_csc = None;
        &mut self.diag
    }

    /// Upper triangle only, `lo < hi`.
    pub fn off_diag(&self) -> &[(usize, usize, f64)] {
        &self.off_diag
    }

    pub fn off_diag_mut(&mut self) -> &mut [(usize, usize, f64)] {
        self.cached_csc = None;
        &mut self.off_diag
    }

    pub fn reserve_off_diag(&mut self, additional: usize) {
        self.off_diag.reserve(additional);
    }

    /// Add symmetric connection: `A[i,i] += w`, `A[j,j] += w`, `A[i,j] = A[j,i] += -w`
    pub fn add_connection(&mut self, i: usize, j: usize, weight: f64) {
        if i == j {
            return;
        }
        self.diag[i] += weight;
        self.diag[j] += weight;
        let (lo, hi) = if i < j { (i, j) } else { (j, i) };
        self.off_diag.push((lo, hi, -weight));
        self.cached_csc = None;
    }

    /// Add anchor: `A[i,i] += weight`, rhs handled separately by caller.
    pub fn add_diagonal(&mut self, i: usize, weight: f64) {
        self.diag[i] += weight;
        self.cached_csc = None;
    }

    /// Raw entry (upper triangle only, lo < hi).
    pub fn add_entry(&mut self, lo: usize, hi: usize, val: f64) {
        debug_assert!(lo < hi);
        self.off_diag.push((lo, hi, val));
        self.cached_csc = None;
    }

    pub fn set_diag(&mut self, i: usize, val: f64) {
        self.diag[i] = val;
        self.cached_csc = None;
    }

    pub fn clear(&mut self) {
        self.diag.fill(0.0);
        self.off_diag.clear();
        self.cached_csc = None;
    }

    pub fn add_connections_from_iter<I>(&mut self, iter: I)
    where
        I: IntoIterator<Item = (usize, usize, f64)>,
    {
        for (i, j, w) in iter {
            self.add_connection(i, j, w);
        }
    }

    pub fn diagonal_mean(&self) -> f64 {
        let sum: f64 = self.diag.iter().sum();
        sum / self.n.max(1) as f64
    }

    pub fn add_uniform_diagonal_shift(&mut self, shift: f64) {
        for d in self.diag.iter_mut() {
            *d += shift;
        }
        self.cached_csc = None;
    }

    pub fn cached_csc(&self) -> Option<&SparseColMat<usize, f64>> {
        self.cached_csc.as_ref()
    }

    /// Builds the CSC so that [`Self::cached_csc`] returns `Some`.
    pub fn ensure_csc(&mut self) {
        self.to_faer_symmetric();
    }

    pub fn to_faer_symmetric(&mut self) -> &SparseColMat<usize, f64> {
        if self.cached_csc.is_none() {
            let mut triplets = Vec::with_capacity(self.n + 2 * self.off_diag.len());
            for (i, &d) in self.diag[..self.n].iter().enumerate() {
                triplets.push(Triplet::new(i, i, d));
            }
            for &(lo, hi, val) in &self.off_diag {
                triplets.push(Triplet::new(lo, hi, val));
                triplets.push(Triplet::new(hi, lo, val));
            }
            self.cached_csc = Some(
                SparseColMat::try_new_from_triplets(self.n, self.n, &triplets)
                    .expect("failed to build faer CSC matrix"),
            );
        }
        self.cached_csc.as_ref().unwrap()
    }

    pub fn spmv_mat(&mut self, x: faer::MatRef<'_, f64>, result: faer::MatMut<'_, f64>) {
        let csc = self.to_faer_symmetric().clone();
        faer::sparse::linalg::matmul::sparse_dense_matmul(
            result,
            faer::Accum::Replace,
            csc.as_ref(),
            x,
            1.0,
            crate::solver::par(),
        );
    }

    /// Allocates temporaries per call; prefer [`Self::spmv_mat`] in loops.
    pub fn spmv(&mut self, x: &[f64], result: &mut [f64]) {
        let x_col = faer::MatRef::from_column_major_slice(x, self.n, 1);
        let r_col = faer::MatMut::from_column_major_slice_mut(result, self.n, 1);
        self.spmv_mat(x_col, r_col);
    }
}

/// Owns a CSC clone, because `LinOp` takes `&self` while [`SparseMatrix`] builds its
/// CSC lazily through `&mut self`.
pub struct SparseMatrixOp {
    csc: SparseColMat<usize, f64>,
    n: usize,
}

/// Borrowing variant of [`SparseMatrixOp`]; call [`SparseMatrix::ensure_csc`] first.
pub struct SparseMatrixOpRef<'a> {
    csc: &'a SparseColMat<usize, f64>,
    n: usize,
}

impl<'a> SparseMatrixOpRef<'a> {
    /// Panics unless the CSC has been built.
    pub fn from_matrix(mat: &'a SparseMatrix) -> Self {
        let csc = mat
            .cached_csc()
            .expect("CSC must be pre-built; call ensure_csc() or to_faer_symmetric() first");
        Self { csc, n: mat.n() }
    }
}

impl std::fmt::Debug for SparseMatrixOpRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SparseMatrixOpRef(n={})", self.n)
    }
}

impl faer::matrix_free::LinOp<f64> for SparseMatrixOpRef<'_> {
    fn apply_scratch(&self, _rhs_ncols: usize, _par: faer::Par) -> StackReq {
        StackReq::EMPTY
    }

    fn nrows(&self) -> usize {
        self.n
    }

    fn ncols(&self) -> usize {
        self.n
    }

    fn apply(
        &self,
        out: faer::MatMut<'_, f64>,
        rhs: faer::MatRef<'_, f64>,
        par: faer::Par,
        _stack: &mut MemStack,
    ) {
        faer::sparse::linalg::matmul::sparse_dense_matmul(
            out,
            faer::Accum::Replace,
            self.csc.as_ref(),
            rhs,
            1.0,
            par,
        );
    }

    fn conj_apply(
        &self,
        out: faer::MatMut<'_, f64>,
        rhs: faer::MatRef<'_, f64>,
        par: faer::Par,
        _stack: &mut MemStack,
    ) {
        faer::sparse::linalg::matmul::sparse_dense_matmul(
            out,
            faer::Accum::Replace,
            self.csc.as_ref(),
            rhs,
            1.0,
            par,
        );
    }
}

impl SparseMatrixOp {
    pub fn from_matrix(mat: &mut SparseMatrix) -> Self {
        let csc = mat.to_faer_symmetric().clone();
        Self { csc, n: mat.n() }
    }
}

impl std::fmt::Debug for SparseMatrixOp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SparseMatrixOp(n={})", self.n)
    }
}

impl faer::matrix_free::LinOp<f64> for SparseMatrixOp {
    fn apply_scratch(&self, _rhs_ncols: usize, _par: faer::Par) -> StackReq {
        StackReq::EMPTY
    }

    fn nrows(&self) -> usize {
        self.n
    }

    fn ncols(&self) -> usize {
        self.n
    }

    fn apply(
        &self,
        out: faer::MatMut<'_, f64>,
        rhs: faer::MatRef<'_, f64>,
        par: faer::Par,
        _stack: &mut MemStack,
    ) {
        faer::sparse::linalg::matmul::sparse_dense_matmul(
            out,
            faer::Accum::Replace,
            self.csc.as_ref(),
            rhs,
            1.0,
            par,
        );
    }

    fn conj_apply(
        &self,
        out: faer::MatMut<'_, f64>,
        rhs: faer::MatRef<'_, f64>,
        par: faer::Par,
        _stack: &mut MemStack,
    ) {
        faer::sparse::linalg::matmul::sparse_dense_matmul(
            out,
            faer::Accum::Replace,
            self.csc.as_ref(),
            rhs,
            1.0,
            par,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_construction_and_spmv() {
        let mut mat = SparseMatrix::new(2);
        mat.set_diag(0, 4.0);
        mat.set_diag(1, 3.0);
        mat.add_entry(0, 1, -1.0);

        let mut result = vec![0.0; 2];
        mat.spmv(&[1.0, 2.0], &mut result);
        assert!((result[0] - 2.0).abs() < 1e-12, "result[0] = {}", result[0]);
        assert!((result[1] - 5.0).abs() < 1e-12, "result[1] = {}", result[1]);
    }

    #[test]
    fn add_connection_symmetric() {
        let mut mat = SparseMatrix::new(2);
        mat.add_connection(0, 1, 2.0);

        assert!((mat.diag()[0] - 2.0).abs() < 1e-12);
        assert!((mat.diag()[1] - 2.0).abs() < 1e-12);
        assert_eq!(mat.off_diag().len(), 1);
        assert!((mat.off_diag()[0].2 - (-2.0)).abs() < 1e-12);
    }

    #[test]
    fn clear_resets() {
        let mut mat = SparseMatrix::new(3);
        mat.add_connection(0, 1, 5.0);
        mat.add_diagonal(2, 3.0);
        mat.clear();

        assert!(mat.diag().iter().all(|&d| d == 0.0));
        assert!(mat.off_diag().is_empty());
    }

    #[test]
    fn sparse_matrix_op_linop() {
        use dyn_stack::MemBuffer;

        let mut mat = SparseMatrix::new(2);
        mat.set_diag(0, 4.0);
        mat.set_diag(1, 3.0);
        mat.add_entry(0, 1, -1.0);

        let op = SparseMatrixOp::from_matrix(&mut mat);

        let x = faer::MatRef::from_column_major_slice(&[1.0, 2.0], 2, 1);
        let mut result = vec![0.0; 2];
        let out = faer::MatMut::from_column_major_slice_mut(&mut result, 2, 1);

        let scratch = op.apply_scratch(1, crate::solver::par());
        let mut buf = MemBuffer::new(scratch);
        let stack = MemStack::new(&mut buf);

        use faer::matrix_free::LinOp;
        op.apply(out, x, crate::solver::par(), stack);

        assert!((result[0] - 2.0).abs() < 1e-12);
        assert!((result[1] - 5.0).abs() < 1e-12);
    }
}
