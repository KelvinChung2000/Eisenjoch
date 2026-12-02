//! Type-I Anderson mixing for fixed-point iteration x = g(x).

pub struct AndersonAccelerator {
    depth: usize,
    dim: usize,
    /// Ring buffer of residuals g(x_k) - x_k.
    residuals: Vec<Vec<f64>>,
    iterates: Vec<Vec<f64>>,
    count: usize,
    last_residual_norm: f64,
}

impl AndersonAccelerator {
    pub fn new(depth: usize, dim: usize) -> Self {
        Self {
            depth,
            dim,
            residuals: Vec::with_capacity(depth + 1),
            iterates: Vec::with_capacity(depth + 1),
            count: 0,
            last_residual_norm: f64::INFINITY,
        }
    }

    /// `residual` is g(x) - x. Returns the accelerated next iterate.
    pub fn step(&mut self, x: &[f64], residual: &[f64]) -> Vec<f64> {
        debug_assert_eq!(x.len(), self.dim);
        debug_assert_eq!(residual.len(), self.dim);

        self.last_residual_norm = residual.iter().map(|r| r * r).sum::<f64>().sqrt();

        if self.residuals.len() < self.depth + 1 {
            self.residuals.push(residual.to_vec());
            self.iterates.push(x.to_vec());
        } else {
            let idx = self.count % (self.depth + 1);
            self.residuals[idx].copy_from_slice(residual);
            self.iterates[idx].copy_from_slice(x);
        }
        self.count += 1;

        let k = self.residuals.len().min(self.count);

        let too_little_history = k < 2;
        if too_little_history {
            let mut result = vec![0.0; self.dim];
            for i in 0..self.dim {
                result[i] = x[i] + residual[i];
            }
            return result;
        }

        // Least squares: minimize ‖R_newest - Σ α_i dR_i‖ with dR_i = R_newest - R_{newest-i}.
        let n_differences = k - 1;

        let newest = (self.count - 1) % k;
        let r_newest = &self.residuals[newest];

        let mut dr: Vec<Vec<f64>> = Vec::with_capacity(n_differences);
        for i in 1..=n_differences {
            let idx = ((self.count as isize - 1 - i as isize).rem_euclid(k as isize)) as usize;
            let r_old = &self.residuals[idx];
            let diff: Vec<f64> = (0..self.dim).map(|j| r_newest[j] - r_old[j]).collect();
            dr.push(diff);
        }

        let mm = dr.len();
        let mut gram = vec![0.0; mm * mm];
        let mut rhs = vec![0.0; mm];

        for i in 0..mm {
            for j in 0..mm {
                gram[i * mm + j] = dot(&dr[i], &dr[j]);
            }
            rhs[i] = dot(&dr[i], r_newest);
        }

        let alpha = solve_small_ls(&mut gram, &mut rhs, mm);

        // x_new = (1 - Σα) g(x_newest) + Σ α_i g(x_{newest-i}), with g(x) = x + r.
        let mut result = vec![0.0; self.dim];
        let sum_alpha: f64 = alpha.iter().sum();

        let x_newest = &self.iterates[newest];
        for j in 0..self.dim {
            result[j] = (1.0 - sum_alpha) * (x_newest[j] + r_newest[j]);
        }

        for (i, &alpha_i) in alpha[..mm].iter().enumerate() {
            let idx =
                ((self.count as isize - 1 - (i + 1) as isize).rem_euclid(k as isize)) as usize;
            let x_old = &self.iterates[idx];
            let r_old = &self.residuals[idx];
            for j in 0..self.dim {
                result[j] += alpha_i * (x_old[j] + r_old[j]);
            }
        }

        result
    }

    /// ‖g(x) - x‖₂ of the latest step.
    pub fn residual_norm(&self) -> f64 {
        self.last_residual_norm
    }
}

#[inline]
fn dot(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

/// Gaussian elimination with partial pivoting on a Tikhonov-regularized m × m system.
fn solve_small_ls(gram: &mut [f64], rhs: &mut [f64], m: usize) -> Vec<f64> {
    if m == 0 {
        return Vec::new();
    }

    let trace: f64 = (0..m).map(|i| gram[i * m + i]).sum();
    let reg = 1e-10 * (trace / m as f64).max(1e-15);
    for i in 0..m {
        gram[i * m + i] += reg;
    }

    let mut alpha = rhs.to_vec();
    let mut a = gram.to_vec();

    for col in 0..m {
        let mut max_val = a[col * m + col].abs();
        let mut max_row = col;
        for row in (col + 1)..m {
            let v = a[row * m + col].abs();
            if v > max_val {
                max_val = v;
                max_row = row;
            }
        }
        if max_val < 1e-15 {
            alpha[col] = 0.0;
            continue;
        }
        if max_row != col {
            for j in 0..m {
                a.swap(col * m + j, max_row * m + j);
            }
            alpha.swap(col, max_row);
        }

        let pivot = a[col * m + col];
        for row in (col + 1)..m {
            let factor = a[row * m + col] / pivot;
            for j in col..m {
                a[row * m + j] -= factor * a[col * m + j];
            }
            alpha[row] -= factor * alpha[col];
        }
    }

    for col in (0..m).rev() {
        let diag = a[col * m + col];
        if diag.abs() < 1e-15 {
            alpha[col] = 0.0;
            continue;
        }
        for j in (col + 1)..m {
            alpha[col] -= a[col * m + j] * alpha[j];
        }
        alpha[col] /= diag;
    }

    alpha
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_fixed_point() {
        let mut aa = AndersonAccelerator::new(3, 1);

        let mut x = vec![0.0];
        for _ in 0..20 {
            let gx = 0.5 * x[0] + 1.0;
            let residual = vec![gx - x[0]];
            x = aa.step(&x, &residual);
        }
        assert!((x[0] - 2.0).abs() < 1e-6, "x = {}", x[0]);
    }

    #[test]
    fn two_dimensional() {
        let mut aa = AndersonAccelerator::new(3, 2);

        let mut x = vec![0.0, 0.0];
        for _ in 0..30 {
            let gx = [0.3 * x[0] + 0.1 * x[1] + 1.0, 0.1 * x[0] + 0.4 * x[1] + 2.0];
            let residual = vec![gx[0] - x[0], gx[1] - x[1]];
            x = aa.step(&x, &residual);
        }

        let expected_x = (1.0 * 0.6 + 0.1 * 2.0) / (0.7 * 0.6 - 0.01);
        let expected_y = (0.7 * 2.0 + 0.1 * 1.0) / (0.7 * 0.6 - 0.01);
        assert!(
            (x[0] - expected_x).abs() < 1e-4,
            "x[0] = {}, expected {}",
            x[0],
            expected_x
        );
        assert!(
            (x[1] - expected_y).abs() < 1e-4,
            "x[1] = {}, expected {}",
            x[1],
            expected_y
        );
    }

    #[test]
    fn residual_norm_decreases() {
        let mut aa = AndersonAccelerator::new(3, 1);
        let mut x = vec![0.0];
        let mut norms = Vec::new();
        for _ in 0..10 {
            let gx = 0.5 * x[0] + 1.0;
            let residual = vec![gx - x[0]];
            x = aa.step(&x, &residual);
            norms.push(aa.residual_norm());
        }
        assert!(norms.last().unwrap() < norms.first().unwrap());
    }
}
