//! Aggregation AMG preconditioner for graph Laplacians: strength-of-connection aggregation,
//! unsmoothed tentative prolongation, Galerkin coarse operators, weighted Jacobi smoothing.

use std::cell::UnsafeCell;

use dyn_stack::{MemStack, StackReq};
use faer::matrix_free::LinOp;
use faer::sparse::{SparseColMat, Triplet};

struct Level {
    n: usize,
    diag: Vec<f64>,
    off_diag_pattern: Vec<(usize, usize)>,
    off_diag_values: Vec<f64>,
    inv_diag: Vec<f64>,
    operator_csc: SparseColMat<usize, f64>,
    /// `None` on the coarsest level.
    prolongation_csc: Option<SparseColMat<usize, f64>>,
    n_coarse: usize,
}

struct LevelWork {
    x: Vec<f64>,
    r: Vec<f64>,
    rhs: Vec<f64>,
    scratch: Vec<f64>,
}

pub struct AmgPreconditioner {
    levels: Vec<Level>,
    work: UnsafeCell<Vec<LevelWork>>,
}

// SAFETY: UnsafeCell workspace is only accessed in apply()/apply_in_place(),
// which faer's CG calls sequentially.
unsafe impl Sync for AmgPreconditioner {}

const MAX_LEVELS: usize = 20;
const COARSE_SIZE: usize = 50;
const JACOBI_WEIGHT: f64 = 2.0 / 3.0;
const SMOOTH_ITERS: usize = 2;
const STRENGTH_THRESHOLD: f64 = 0.08;
const UNASSIGNED: usize = usize::MAX;
const REBUILD_RELATIVE_CHANGE: f64 = 0.1;
const COARSEST_JACOBI_ITERS_PER_NODE: usize = 3;
const COARSEST_JACOBI_ITERS_MIN: usize = 20;
const COARSEST_JACOBI_ITERS_MAX: usize = 200;
const COARSE_DIAG_FLOOR_RATIO: f64 = 1e-3;
const INV_DIAG_CAP_RATIO: f64 = 1e-6;
const DIAG_MEAN_FLOOR: f64 = 1e-12;
const ZERO_PIVOT_EPS: f64 = 1e-30;

impl AmgPreconditioner {
    pub fn setup(n: usize, diag: &[f64], off_diag: &[(usize, usize, f64)]) -> Self {
        let mut levels = Vec::new();
        let mut work_vec = Vec::new();

        let mut cur_n = n;
        let mut cur_diag = diag.to_vec();
        let mut cur_off_diag: Vec<(usize, usize, f64)> = off_diag.to_vec();

        for _ in 0..MAX_LEVELS {
            if cur_n <= COARSE_SIZE {
                break;
            }

            let mut adj: Vec<Vec<(usize, f64)>> = vec![Vec::new(); cur_n];
            for &(i, j, v) in &cur_off_diag {
                adj[i].push((j, v));
                adj[j].push((i, v));
            }

            let strong_adj = strong_connections(&adj);
            let mut aggregate_of = vec![UNASSIGNED; cur_n];
            let mut n_agg = seed_aggregates(&strong_adj, &mut aggregate_of);
            attach_to_strongest_neighbor(&adj, &mut aggregate_of, &mut n_agg);

            if n_agg == 0 || n_agg >= cur_n {
                break;
            }

            // P_tent[i, agg(i)] = 1 keeps the constant near-null vector exact: P_tent · 1 = 1.
            let mut p_tent_triplets = Vec::with_capacity(cur_n);
            for (i, &agg_i) in aggregate_of[..cur_n].iter().enumerate() {
                p_tent_triplets.push(Triplet {
                    row: i,
                    col: agg_i,
                    val: 1.0,
                });
            }
            let p_tent =
                SparseColMat::<usize, f64>::try_new_from_triplets(cur_n, n_agg, &p_tent_triplets)
                    .unwrap();

            let inv_diag = capped_inverse_diag(&cur_diag, cur_n);

            let off_diag_pattern: Vec<(usize, usize)> =
                cur_off_diag.iter().map(|&(i, j, _)| (i, j)).collect();
            let off_diag_values: Vec<f64> = cur_off_diag.iter().map(|&(_, _, v)| v).collect();
            let operator_csc =
                build_symmetric_csc(cur_n, &cur_diag, &off_diag_pattern, &off_diag_values);

            // Unsmoothed P_tent: smoothing breaks null-space preservation when A = L + εI,
            // and the V-cycle loses SPD.
            let p_csc = p_tent;

            let (coarse_diag, coarse_off_diag) =
                galerkin_coarse_operator(cur_n, n_agg, &cur_diag, &cur_off_diag, &p_csc);

            levels.push(Level {
                n: cur_n,
                diag: cur_diag.clone(),
                off_diag_pattern,
                off_diag_values,
                inv_diag,
                operator_csc,
                prolongation_csc: Some(p_csc),
                n_coarse: n_agg,
            });

            work_vec.push(LevelWork {
                x: vec![0.0; cur_n],
                r: vec![0.0; cur_n],
                rhs: vec![0.0; cur_n],
                scratch: vec![0.0; cur_n],
            });

            cur_n = n_agg;
            cur_diag = coarse_diag;
            cur_off_diag = coarse_off_diag;
        }

        let off_diag_pattern: Vec<(usize, usize)> =
            cur_off_diag.iter().map(|&(i, j, _)| (i, j)).collect();
        let off_diag_values: Vec<f64> = cur_off_diag.iter().map(|&(_, _, v)| v).collect();
        let operator_csc =
            build_symmetric_csc(cur_n, &cur_diag, &off_diag_pattern, &off_diag_values);

        let inv_diag = capped_inverse_diag(&cur_diag, cur_n);

        levels.push(Level {
            n: cur_n,
            diag: cur_diag,
            off_diag_pattern,
            off_diag_values,
            inv_diag,
            operator_csc,
            prolongation_csc: None,
            n_coarse: 0,
        });

        work_vec.push(LevelWork {
            x: vec![0.0; cur_n],
            r: vec![0.0; cur_n],
            rhs: vec![0.0; cur_n],
            scratch: vec![0.0; cur_n],
        });

        let mut amg = Self {
            levels,
            work: UnsafeCell::new(work_vec),
        };
        amg.check_spd();
        amg
    }

    /// Rebuilds the whole hierarchy, since aggregation depends on the values.
    pub fn update_values(&mut self, diag: &[f64], off_diag: &[(usize, usize, f64)]) {
        let n = self.levels[0].n;
        *self = Self::setup(n, diag, off_diag);
    }

    pub fn needs_rebuild(&self, new_diag: &[f64], new_off_diag: &[(usize, usize, f64)]) -> bool {
        let lvl = &self.levels[0];
        if new_off_diag.len() != lvl.off_diag_pattern.len() {
            return true;
        }
        for (idx, &(i, j, _)) in new_off_diag.iter().enumerate() {
            if (i, j) != lvl.off_diag_pattern[idx] {
                return true;
            }
        }
        let old_norm_sq: f64 = lvl.diag.iter().map(|d| d * d).sum::<f64>()
            + lvl.off_diag_values.iter().map(|v| v * v).sum::<f64>();
        let mut diff_norm_sq = 0.0;
        for (i, &d) in new_diag.iter().enumerate() {
            let delta = d - lvl.diag[i];
            diff_norm_sq += delta * delta;
        }
        for (idx, &(_, _, v)) in new_off_diag.iter().enumerate() {
            let delta = v - lvl.off_diag_values[idx];
            diff_norm_sq += delta * delta;
        }
        let old_norm = old_norm_sq.sqrt().max(1e-30);
        diff_norm_sq.sqrt() / old_norm > REBUILD_RELATIVE_CHANGE
    }

    pub fn v_cycle(&mut self, rhs: &[f64], z: &mut [f64]) {
        let work = self.work.get_mut();
        work[0].rhs.copy_from_slice(rhs);
        work[0].x.fill(0.0);
        Self::v_cycle_level(&self.levels, work, 0);
        z.copy_from_slice(&work[0].x);
    }

    fn v_cycle_level(levels: &[Level], work: &mut [LevelWork], level: usize) {
        let lvl = &levels[level];
        let n = lvl.n;
        let csc = &lvl.operator_csc;

        if level == levels.len() - 1 {
            let wrk = &mut work[level];
            let iters = (n * COARSEST_JACOBI_ITERS_PER_NODE)
                .clamp(COARSEST_JACOBI_ITERS_MIN, COARSEST_JACOBI_ITERS_MAX);
            for _ in 0..iters {
                jacobi_smooth(
                    csc,
                    &lvl.inv_diag,
                    &mut wrk.x,
                    &wrk.rhs,
                    &mut wrk.scratch,
                    n,
                );
            }
            return;
        }

        let p_csc = lvl.prolongation_csc.as_ref().unwrap();
        let n_coarse = lvl.n_coarse;

        for _ in 0..SMOOTH_ITERS {
            let wrk = &mut work[level];
            jacobi_smooth(
                csc,
                &lvl.inv_diag,
                &mut wrk.x,
                &wrk.rhs,
                &mut wrk.scratch,
                n,
            );
        }

        {
            let wrk = &mut work[level];
            let x_col = faer::MatRef::from_column_major_slice(&wrk.x, n, 1);
            let mut r_col = faer::MatMut::from_column_major_slice_mut(&mut wrk.r, n, 1);
            faer::sparse::linalg::matmul::sparse_dense_matmul(
                r_col.as_mut(),
                faer::Accum::Replace,
                csc.as_ref(),
                x_col,
                1.0,
                faer::Par::Seq,
            );
            for i in 0..n {
                wrk.r[i] = wrk.rhs[i] - wrk.r[i];
            }
        }

        {
            let (work_fine, work_rest) = work.split_at_mut(level + 1);
            let wrk_fine = &work_fine[level];
            let wrk_coarse = &mut work_rest[0];
            wrk_coarse.x.fill(0.0);

            let r_col = faer::MatRef::from_column_major_slice(&wrk_fine.r, n, 1);
            let mut rhs_c =
                faer::MatMut::from_column_major_slice_mut(&mut wrk_coarse.rhs, n_coarse, 1);
            faer::sparse::linalg::matmul::sparse_dense_matmul(
                rhs_c.as_mut(),
                faer::Accum::Replace,
                p_csc.as_ref().transpose(),
                r_col,
                1.0,
                faer::Par::Seq,
            );
        }

        Self::v_cycle_level(levels, work, level + 1);

        {
            let (work_fine, work_rest) = work.split_at_mut(level + 1);
            let wrk_fine = &mut work_fine[level];
            let wrk_coarse = &work_rest[0];

            let xc = faer::MatRef::from_column_major_slice(&wrk_coarse.x, n_coarse, 1);
            let mut xf = faer::MatMut::from_column_major_slice_mut(&mut wrk_fine.x, n, 1);
            faer::sparse::linalg::matmul::sparse_dense_matmul(
                xf.as_mut(),
                faer::Accum::Add,
                p_csc.as_ref(),
                xc,
                1.0,
                faer::Par::Seq,
            );
        }

        for _ in 0..SMOOTH_ITERS {
            let wrk = &mut work[level];
            jacobi_smooth(
                csc,
                &lvl.inv_diag,
                &mut wrk.x,
                &wrk.rhs,
                &mut wrk.scratch,
                n,
            );
        }
    }

    fn check_spd(&mut self) {
        let n = self.levels[0].n;
        if n == 0 {
            return;
        }
        let test_rhs: Vec<f64> = (0..n).map(|i| ((i * 7 + 3) as f64).sin()).collect();
        let mut test_z = vec![0.0; n];
        self.v_cycle(&test_rhs, &mut test_z);
        let rtz: f64 = test_rhs.iter().zip(test_z.iter()).map(|(r, z)| r * z).sum();
        let z_norm: f64 = test_z.iter().map(|z| z * z).sum::<f64>().sqrt();
        let has_nan = test_z.iter().any(|z| z.is_nan() || z.is_infinite());
        if has_nan || rtz <= 0.0 {
            eprintln!(
                "AMG WARNING: V-cycle not SPD! rtz={:.6e} z_norm={:.6e} nan={} n={} levels={}",
                rtz,
                z_norm,
                has_nan,
                n,
                self.num_levels()
            );
            for (i, lvl) in self.levels.iter().enumerate() {
                let d_min = lvl.diag.iter().copied().fold(f64::INFINITY, f64::min);
                let d_max = lvl.diag.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                eprintln!(
                    "  level {}: n={} diag=[{:.3e}, {:.3e}]",
                    i, lvl.n, d_min, d_max
                );
            }
        }
    }

    pub fn num_levels(&self) -> usize {
        self.levels.len()
    }

    pub fn level_sizes(&self) -> Vec<usize> {
        self.levels.iter().map(|l| l.n).collect()
    }
}

impl std::fmt::Debug for AmgPreconditioner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "AmgPreconditioner(levels={}, sizes={:?})",
            self.num_levels(),
            self.level_sizes()
        )
    }
}

impl faer::matrix_free::LinOp<f64> for AmgPreconditioner {
    fn apply_scratch(&self, _rhs_ncols: usize, _par: faer::Par) -> StackReq {
        StackReq::EMPTY
    }

    fn nrows(&self) -> usize {
        self.levels[0].n
    }

    fn ncols(&self) -> usize {
        self.levels[0].n
    }

    fn apply(
        &self,
        mut out: faer::MatMut<'_, f64>,
        rhs: faer::MatRef<'_, f64>,
        _par: faer::Par,
        _stack: &mut MemStack,
    ) {
        let n = self.nrows();
        let ncols = rhs.ncols();
        let work = unsafe { &mut *self.work.get() };

        for col in 0..ncols {
            work[0].rhs.resize(n, 0.0);
            for i in 0..n {
                work[0].rhs[i] = rhs[(i, col)];
            }
            work[0].x.fill(0.0);
            Self::v_cycle_level(&self.levels, work, 0);
            for i in 0..n {
                out[(i, col)] = work[0].x[i];
            }
        }
    }

    fn conj_apply(
        &self,
        out: faer::MatMut<'_, f64>,
        rhs: faer::MatRef<'_, f64>,
        par: faer::Par,
        stack: &mut MemStack,
    ) {
        self.apply(out, rhs, par, stack);
    }
}

impl faer::matrix_free::Precond<f64> for AmgPreconditioner {
    fn apply_in_place_scratch(&self, _rhs_ncols: usize, _par: faer::Par) -> StackReq {
        StackReq::EMPTY
    }

    fn apply_in_place(
        &self,
        mut rhs: faer::MatMut<'_, f64>,
        _par: faer::Par,
        _stack: &mut MemStack,
    ) {
        let n = self.nrows();
        let ncols = rhs.ncols();
        let work = unsafe { &mut *self.work.get() };

        for col in 0..ncols {
            work[0].rhs.resize(n, 0.0);
            for i in 0..n {
                work[0].rhs[i] = rhs[(i, col)];
            }
            work[0].x.fill(0.0);
            Self::v_cycle_level(&self.levels, work, 0);
            for i in 0..n {
                rhs[(i, col)] = work[0].x[i];
            }
        }
    }

    fn conj_apply_in_place(
        &self,
        rhs: faer::MatMut<'_, f64>,
        par: faer::Par,
        stack: &mut MemStack,
    ) {
        self.apply_in_place(rhs, par, stack);
    }
}

/// `offdiag_pattern` holds the upper triangle only.
fn build_symmetric_csc(
    n: usize,
    diag: &[f64],
    offdiag_pattern: &[(usize, usize)],
    off_diag_values: &[f64],
) -> SparseColMat<usize, f64> {
    let mut triplets = Vec::with_capacity(n + offdiag_pattern.len() * 2);
    for (i, &d) in diag[..n].iter().enumerate() {
        triplets.push(Triplet {
            row: i,
            col: i,
            val: d,
        });
    }
    for (idx, &(i, j)) in offdiag_pattern.iter().enumerate() {
        let v = off_diag_values[idx];
        triplets.push(Triplet {
            row: i,
            col: j,
            val: v,
        });
        triplets.push(Triplet {
            row: j,
            col: i,
            val: v,
        });
    }
    SparseColMat::<usize, f64>::try_new_from_triplets(n, n, &triplets).unwrap()
}

fn strong_connections(adj: &[Vec<(usize, f64)>]) -> Vec<Vec<usize>> {
    adj.iter()
        .map(|neighbors| {
            let max_abs = neighbors
                .iter()
                .map(|&(_, v)| v.abs())
                .fold(0.0f64, f64::max);
            let threshold = STRENGTH_THRESHOLD * max_abs;
            neighbors
                .iter()
                .filter(|&&(_, v)| v.abs() >= threshold)
                .map(|&(j, _)| j)
                .collect()
        })
        .collect()
}

/// Returns the number of aggregates created.
fn seed_aggregates(strong_adj: &[Vec<usize>], aggregate_of: &mut [usize]) -> usize {
    let mut n_agg = 0usize;
    for i in 0..strong_adj.len() {
        if aggregate_of[i] != UNASSIGNED {
            continue;
        }
        let all_free = strong_adj[i].iter().all(|&j| aggregate_of[j] == UNASSIGNED);
        if !all_free {
            continue;
        }
        let ag = n_agg;
        n_agg += 1;
        aggregate_of[i] = ag;
        for &j in &strong_adj[i] {
            aggregate_of[j] = ag;
        }
    }
    n_agg
}

/// Nodes with no assigned neighbor become singleton aggregates.
fn attach_to_strongest_neighbor(
    adj: &[Vec<(usize, f64)>],
    aggregate_of: &mut [usize],
    n_agg: &mut usize,
) {
    for i in 0..adj.len() {
        if aggregate_of[i] != UNASSIGNED {
            continue;
        }
        let mut best_agg = UNASSIGNED;
        let mut best_strength = 0.0f64;
        for &(j, v) in &adj[i] {
            if aggregate_of[j] != UNASSIGNED && v.abs() > best_strength {
                best_strength = v.abs();
                best_agg = aggregate_of[j];
            }
        }
        if best_agg != UNASSIGNED {
            aggregate_of[i] = best_agg;
        } else {
            aggregate_of[i] = *n_agg;
            *n_agg += 1;
        }
    }
}

fn capped_inverse_diag(diag: &[f64], n: usize) -> Vec<f64> {
    let diag_mean = diag.iter().sum::<f64>() / n.max(1) as f64;
    let inv_diag_cap = 1.0 / (INV_DIAG_CAP_RATIO * diag_mean.abs().max(DIAG_MEAN_FLOOR));
    diag.iter()
        .map(|&d| {
            let inv = if d.abs() > ZERO_PIVOT_EPS {
                1.0 / d
            } else {
                1.0
            };
            inv.min(inv_diag_cap)
        })
        .collect()
}

/// A_c = Pᵀ A P as (diagonal, upper-triangle off-diagonal).
fn galerkin_coarse_operator(
    n: usize,
    n_coarse: usize,
    diag: &[f64],
    off_diag: &[(usize, usize, f64)],
    p_csc: &SparseColMat<usize, f64>,
) -> (Vec<f64>, Vec<(usize, usize, f64)>) {
    let mut p_rows: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
    let p_ref = p_csc.as_ref();
    for col in 0..n_coarse {
        for (row, &val) in p_ref.row_idx_of_col(col).zip(p_ref.val_of_col(col).iter()) {
            p_rows[row].push((col, val));
        }
    }

    let mut coarse_diag = vec![0.0f64; n_coarse];
    let mut coarse_offdiag_map: std::collections::BTreeMap<(usize, usize), f64> =
        std::collections::BTreeMap::new();

    for i in 0..n {
        let a_ii = diag[i];
        for k1 in 0..p_rows[i].len() {
            let (ci1, pi1) = p_rows[i][k1];
            coarse_diag[ci1] += pi1 * a_ii * pi1;
            for &(ci2, pi2) in &p_rows[i][k1 + 1..] {
                let val = pi1 * a_ii * pi2;
                let (lo, hi) = if ci1 < ci2 { (ci1, ci2) } else { (ci2, ci1) };
                *coarse_offdiag_map.entry((lo, hi)).or_insert(0.0) += val;
            }
        }
    }

    // `off_diag` is upper-triangle, so each entry stands for both (i,j) and (j,i).
    for &(i, j, a_ij) in off_diag {
        for &(ci, pi) in &p_rows[i] {
            for &(cj, pj) in &p_rows[j] {
                let val = pi * a_ij * pj;
                if ci == cj {
                    coarse_diag[ci] += 2.0 * val;
                } else {
                    let (lo, hi) = if ci < cj { (ci, cj) } else { (cj, ci) };
                    *coarse_offdiag_map.entry((lo, hi)).or_insert(0.0) += val;
                }
            }
        }
    }

    let fine_diag_mean = diag.iter().sum::<f64>() / n.max(1) as f64;
    let floor = COARSE_DIAG_FLOOR_RATIO * fine_diag_mean.abs().max(DIAG_MEAN_FLOOR);
    for d in coarse_diag.iter_mut() {
        if *d < floor {
            *d = floor;
        }
    }

    let coarse_off_diag: Vec<(usize, usize, f64)> = coarse_offdiag_map
        .into_iter()
        .map(|((lo, hi), v)| (lo, hi, v))
        .collect();

    (coarse_diag, coarse_off_diag)
}

fn jacobi_smooth(
    operator_csc: &SparseColMat<usize, f64>,
    inv_diag: &[f64],
    x: &mut [f64],
    rhs: &[f64],
    scratch: &mut [f64],
    n: usize,
) {
    let x_col = faer::MatRef::from_column_major_slice(x, n, 1);
    let mut s_col = faer::MatMut::from_column_major_slice_mut(scratch, n, 1);
    faer::sparse::linalg::matmul::sparse_dense_matmul(
        s_col.as_mut(),
        faer::Accum::Replace,
        operator_csc.as_ref(),
        x_col,
        1.0,
        faer::Par::Seq,
    );
    for i in 0..n {
        x[i] += JACOBI_WEIGHT * inv_diag[i] * (rhs[i] - scratch[i]);
    }
}

pub fn dot(a: &[f64], b: &[f64]) -> f64 {
    debug_assert_eq!(a.len(), b.len());
    a.iter().zip(b.iter()).map(|(ai, bi)| ai * bi).sum()
}

pub fn spmv(diag: &[f64], off_diag: &[(usize, usize, f64)], x: &[f64], result: &mut [f64]) {
    let n = diag.len();
    for i in 0..n {
        result[i] = diag[i] * x[i];
    }
    for &(i, j, w) in off_diag {
        result[i] += w * x[j];
        result[j] += w * x[i];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn laplacian_1d(n: usize) -> (Vec<f64>, Vec<(usize, usize, f64)>) {
        let mut diag = vec![2.0; n];
        diag[0] = 2.0;
        diag[n - 1] = 2.0;
        let off_diag: Vec<(usize, usize, f64)> = (0..n - 1).map(|i| (i, i + 1, -1.0)).collect();
        (diag, off_diag)
    }

    #[test]
    fn amg_structure_builds() {
        let n = 100;
        let (diag, off_diag) = laplacian_1d(n);
        let amg = AmgPreconditioner::setup(n, &diag, &off_diag);
        assert!(amg.num_levels() >= 2, "Should have multiple AMG levels");
    }

    #[test]
    fn amg_v_cycle_reduces_residual() {
        let n = 64;
        let (diag, off_diag) = laplacian_1d(n);
        let mut amg = AmgPreconditioner::setup(n, &diag, &off_diag);

        let rhs = vec![1.0; n];
        let mut z = vec![0.0; n];
        amg.v_cycle(&rhs, &mut z);

        let z_norm: f64 = z.iter().map(|v| v * v).sum::<f64>().sqrt();
        assert!(z_norm > 1e-10, "V-cycle result should be non-trivial");

        let rtz: f64 = rhs.iter().zip(z.iter()).map(|(r, z)| r * z).sum();
        assert!(rtz > 0.0, "V-cycle should be SPD, got rtz={:.6e}", rtz);
    }

    #[test]
    fn amg_preconditioned_cg_converges() {
        let n = 100;
        let (diag, off_diag) = laplacian_1d(n);
        let rhs = vec![1.0; n];
        let mut x = vec![0.0; n];
        let mut amg = AmgPreconditioner::setup(n, &diag, &off_diag);

        let rhs_norm = dot(&rhs, &rhs).sqrt().max(1e-12);
        let mut r = vec![0.0; n];
        let mut ax = vec![0.0; n];
        spmv(&diag, &off_diag, &x, &mut ax);
        for i in 0..n {
            r[i] = rhs[i] - ax[i];
        }

        let mut z = vec![0.0; n];
        amg.v_cycle(&r, &mut z);
        let mut p = z.clone();
        let mut rz_old = dot(&r, &z);
        let mut ap = vec![0.0; n];

        let mut converged = false;
        for _iter in 0..200 {
            spmv(&diag, &off_diag, &p, &mut ap);
            let alpha = rz_old / dot(&p, &ap).max(1e-16);
            for i in 0..n {
                x[i] += alpha * p[i];
                r[i] -= alpha * ap[i];
            }
            if dot(&r, &r).sqrt() / rhs_norm < 1e-6 {
                converged = true;
                break;
            }
            amg.v_cycle(&r, &mut z);
            let rz_new = dot(&r, &z);
            let beta = rz_new / rz_old;
            for i in 0..n {
                p[i] = z[i] + beta * p[i];
            }
            rz_old = rz_new;
        }

        assert!(converged, "AMG-preconditioned CG should converge");
    }

    #[test]
    fn amg_larger_1d_chain() {
        let n = 200;
        let (diag, off_diag) = laplacian_1d(n);
        let rhs = vec![1.0; n];
        let mut x = vec![0.0; n];

        let mut mat = crate::solver::SparseMatrix::new(n);
        for (i, &d) in diag.iter().enumerate() {
            mat.set_diag(i, d);
        }
        for &(lo, hi, val) in &off_diag {
            mat.add_entry(lo, hi, val);
        }

        let op = crate::solver::sparse_matrix::SparseMatrixOp::from_matrix(&mut mat);
        let amg = AmgPreconditioner::setup(n, &diag, &off_diag);

        assert!(
            amg.num_levels() >= 2,
            "200-node chain should have >= 2 SA-AMG levels, got {}",
            amg.num_levels()
        );

        let rhs_mat = faer::MatRef::from_column_major_slice(&rhs, n, 1);
        let x_mat = faer::MatMut::from_column_major_slice_mut(&mut x, n, 1);
        let result = crate::solver::solve_cg(&op, &amg, rhs_mat, x_mat, 1e-8, 200);

        assert!(
            result.converged,
            "AMG+CG on 200-node chain should converge, residual={}",
            result.residual
        );
    }

    #[test]
    fn amg_irregular_graph_laplacian() {
        let n = 100;
        let mut diag = vec![0.0f64; n];
        let mut off_diag = Vec::new();

        for i in 0..n - 1 {
            diag[i] += 1.0;
            diag[i + 1] += 1.0;
            off_diag.push((i, i + 1, -1.0));
        }

        let strong_pairs = [(0, 50, 100.0), (10, 90, 50.0), (25, 75, 200.0)];
        for &(i, j, w) in &strong_pairs {
            diag[i] += w;
            diag[j] += w;
            off_diag.push((i, j, -w));
        }

        for d in diag.iter_mut() {
            *d += 0.01;
        }

        let rhs = vec![1.0; n];
        let mut x = vec![0.0; n];

        let mut mat = crate::solver::SparseMatrix::new(n);
        for (i, &d) in diag.iter().enumerate() {
            mat.set_diag(i, d);
        }
        for &(lo, hi, val) in &off_diag {
            mat.add_entry(lo, hi, val);
        }

        let op = crate::solver::sparse_matrix::SparseMatrixOp::from_matrix(&mut mat);
        let amg = AmgPreconditioner::setup(n, &diag, &off_diag);

        let rhs_mat = faer::MatRef::from_column_major_slice(&rhs, n, 1);
        let x_mat = faer::MatMut::from_column_major_slice_mut(&mut x, n, 1);
        let result = crate::solver::solve_cg(&op, &amg, rhs_mat, x_mat, 1e-8, 300);

        assert!(
            result.converged,
            "SA-AMG+CG on irregular graph should converge, residual={}, iters={}",
            result.residual, result.iterations
        );
    }

    #[test]
    fn amg_kirchhoff_like_2d() {
        let nx = 20;
        let ny = 20;
        let n = nx * ny;
        let mut diag = vec![0.01f64; n];
        let mut off_diag = Vec::new();

        for y in 0..ny {
            for x in 0..nx {
                let i = y * nx + x;
                if x + 1 < nx {
                    let j = y * nx + (x + 1);
                    let w = 1.0 + 99.0 * ((i * 7 + j * 13) % 100) as f64 / 100.0;
                    diag[i] += w;
                    diag[j] += w;
                    off_diag.push((i, j, -w));
                }
                if y + 1 < ny {
                    let j = (y + 1) * nx + x;
                    let w = 1.0 + 99.0 * ((i * 11 + j * 3) % 100) as f64 / 100.0;
                    diag[i] += w;
                    diag[j] += w;
                    off_diag.push((i, j, -w));
                }
            }
        }

        let rhs = vec![1.0; n];
        let mut x = vec![0.0; n];

        let mut mat = crate::solver::SparseMatrix::new(n);
        for (i, &d) in diag.iter().enumerate() {
            mat.set_diag(i, d);
        }
        for &(lo, hi, val) in &off_diag {
            mat.add_entry(lo, hi, val);
        }

        let op = crate::solver::sparse_matrix::SparseMatrixOp::from_matrix(&mut mat);
        let amg = AmgPreconditioner::setup(n, &diag, &off_diag);

        let rhs_mat = faer::MatRef::from_column_major_slice(&rhs, n, 1);
        let x_mat = faer::MatMut::from_column_major_slice_mut(&mut x, n, 1);
        let result = crate::solver::solve_cg(&op, &amg, rhs_mat, x_mat, 1e-8, 500);

        assert!(
            result.converged,
            "SA-AMG+CG on 2D Kirchhoff-like grid should converge, residual={}, iters={}",
            result.residual, result.iterations
        );
    }
}
