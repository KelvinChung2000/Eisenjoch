//! Gradient of the weighted-average smoothing of HPWL with a fixed `wl_coeff`, matching nextpnr's
//! placer_static.cc.

const EXP_CLAMP_MIN: f64 = -3000.0;

/// Accumulates into `grad_out`.
pub fn wa_axis_grad(coords: &[f64], wl_coeff: f64, grad_out: &mut [f64]) {
    let n = coords.len();
    if n < 2 {
        return;
    }
    debug_assert_eq!(grad_out.len(), n);

    let center = coords.iter().sum::<f64>() / n as f64;

    let mut max_exps = vec![0.0; n];
    let mut min_exps = vec![0.0; n];
    let mut sum_max = 0.0;
    let mut sum_min = 0.0;
    let mut x_max_sum = 0.0;
    let mut x_min_sum = 0.0;

    for (i, &x) in coords.iter().enumerate() {
        let max_arg = (wl_coeff * (x - center)).max(EXP_CLAMP_MIN);
        max_exps[i] = max_arg.exp();
        sum_max += max_exps[i];
        x_max_sum += x * max_exps[i];

        let min_arg = (wl_coeff * (center - x)).max(EXP_CLAMP_MIN);
        min_exps[i] = min_arg.exp();
        sum_min += min_exps[i];
        x_min_sum += x * min_exps[i];
    }

    if sum_max < 1e-30 || sum_min < 1e-30 {
        return;
    }

    let inv_sum_max = 1.0 / sum_max;
    let inv_sum_min = 1.0 / sum_min;
    let inv_sum_max2 = inv_sum_max * inv_sum_max;
    let inv_sum_min2 = inv_sum_min * inv_sum_min;

    for (i, &x) in coords.iter().enumerate() {
        let d_max = max_exps[i] * inv_sum_max
            + wl_coeff * max_exps[i] * (x * sum_max - x_max_sum) * inv_sum_max2;

        let d_min = min_exps[i] * inv_sum_min
            - wl_coeff * min_exps[i] * (x * sum_min - x_min_sum) * inv_sum_min2;

        grad_out[i] += d_max - d_min;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wa_axis_value(coords: &[f64], wl_coeff: f64) -> f64 {
        let center = coords.iter().sum::<f64>() / coords.len() as f64;
        let smooth_extreme = |sign: f64| {
            let weights = coords
                .iter()
                .map(|x| (sign * wl_coeff * (x - center)).exp());
            let weighted: f64 = coords.iter().zip(weights.clone()).map(|(x, w)| x * w).sum();
            weighted / weights.sum::<f64>()
        };
        smooth_extreme(1.0) - smooth_extreme(-1.0)
    }

    #[test]
    fn gradient_finite_differences() {
        let coords = [1.0, 4.0, 2.0, 6.0];
        let wl_coeff = 0.5;
        let eps = 1e-6;

        let mut grad = [0.0; 4];
        wa_axis_grad(&coords, wl_coeff, &mut grad);

        for i in 0..coords.len() {
            let value_at = |offset: f64| {
                let mut moved = coords;
                moved[i] += offset;
                wa_axis_value(&moved, wl_coeff)
            };
            let fd = (value_at(eps) - value_at(-eps)) / (2.0 * eps);
            assert!(
                (fd - grad[i]).abs() < 1e-4,
                "Gradient mismatch at pin {i}: fd={fd}, analytic={}",
                grad[i]
            );
        }
    }
}
