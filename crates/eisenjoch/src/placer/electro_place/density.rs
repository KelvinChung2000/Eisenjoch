//! ElectroPlace density field: bin cells by fractional overlap, then solve
//! Poisson spectrally with DCT/DST transforms as upstream `placer_static.cc` does.

use rustdct::DctPlanner;
use std::f64::consts::PI;

/// Next power of two at or above `max(width, height)`.
pub fn grid_size(width: usize, height: usize) -> usize {
    let m = width.max(height);
    m.next_power_of_two().max(4)
}

/// Returns `(x_lo, x_hi, y_lo, y_hi, bx_lo, bx_hi, by_lo, by_hi)` for a
/// unit-area cell centered at `(cx, cy)`.
#[inline]
fn cell_bin_overlap(
    cx: f64,
    cy: f64,
    grid_w: usize,
    grid_h: usize,
) -> (f64, f64, f64, f64, usize, usize, usize, usize) {
    let x_lo = cx - 0.5;
    let x_hi = cx + 0.5;
    let y_lo = cy - 0.5;
    let y_hi = cy + 0.5;

    let bx_lo = (x_lo.floor() as i32).max(0) as usize;
    let bx_hi = (x_hi.ceil() as usize).min(grid_w);
    let by_lo = (y_lo.floor() as i32).max(0) as usize;
    let by_hi = (y_hi.ceil() as usize).min(grid_h);

    (x_lo, x_hi, y_lo, y_hi, bx_lo, bx_hi, by_lo, by_hi)
}

#[inline]
fn bin_overlap_area(x_lo: f64, x_hi: f64, y_lo: f64, y_hi: f64, bx: usize, by: usize) -> f64 {
    let ox = (x_hi.min(bx as f64 + 1.0) - x_lo.max(bx as f64)).max(0.0);
    let oy = (y_hi.min(by as f64 + 1.0) - y_lo.max(by as f64)).max(0.0);
    ox * oy
}

/// Each cell has unit area; a bin's density sums its fractional overlaps.
pub fn compute_concrete_density(
    cell_x: &[f64],
    cell_y: &[f64],
    grid_w: usize,
    grid_h: usize,
) -> Vec<f64> {
    let mut density = vec![0.0; grid_w * grid_h];

    for i in 0..cell_x.len() {
        let (x_lo, x_hi, y_lo, y_hi, bx_lo, bx_hi, by_lo, by_hi) =
            cell_bin_overlap(cell_x[i], cell_y[i], grid_w, grid_h);

        for by in by_lo..by_hi {
            for bx in bx_lo..bx_hi {
                density[by * grid_w + bx] += bin_overlap_area(x_lo, x_hi, y_lo, y_hi, bx, by);
            }
        }
    }

    density
}

/// `sum(max(0, d - 1)) / sum(d)`; zero when nothing overlaps.
pub fn compute_overlap(concrete_density: &[f64]) -> f64 {
    let total: f64 = concrete_density.iter().sum();
    if total < 1e-30 {
        return 0.0;
    }
    let overflow: f64 = concrete_density.iter().map(|&d| (d - 1.0).max(0.0)).sum();
    overflow / total
}

/// Electric field `(Ex, Ey)` of the density minus its target.
pub fn compute_density_field(
    density: &[f64],
    grid_w: usize,
    grid_h: usize,
    target_density: f64,
) -> (Vec<f64>, Vec<f64>) {
    let n = grid_w * grid_h;

    let avg_density = density.iter().sum::<f64>() / n as f64;
    let target = target_density * avg_density.max(1e-30);
    let mut rho: Vec<f64> = density.iter().map(|&d| d - target).collect();

    let mut planner = DctPlanner::new();
    dct2_2d(&mut rho, grid_w, grid_h, &mut planner);

    // DCT-II normalisation: halve the DC row and column.
    let scale = 4.0 / (grid_w as f64 * grid_h as f64);
    for ky in 0..grid_h {
        for kx in 0..grid_w {
            let idx = ky * grid_w + kx;
            let mut s = scale;
            if kx == 0 {
                s *= 0.5;
            }
            if ky == 0 {
                s *= 0.5;
            }
            rho[idx] *= s;
        }
    }

    let mut phi = vec![0.0; n];
    let mut ex_spec = vec![0.0; n];
    let mut ey_spec = vec![0.0; n];

    for ky in 0..grid_h {
        let wy = PI * ky as f64 / grid_h as f64;
        let wy2 = 2.0 * (1.0 - wy.cos());
        for kx in 0..grid_w {
            let idx = ky * grid_w + kx;
            let wx = PI * kx as f64 / grid_w as f64;
            let wx2 = 2.0 * (1.0 - wx.cos());
            let denom = wx2 + wy2;

            if denom < 1e-30 {
                phi[idx] = 0.0;
                ex_spec[idx] = 0.0;
                ey_spec[idx] = 0.0;
            } else {
                phi[idx] = rho[idx] / denom;
                ex_spec[idx] = phi[idx] * wx;
                ey_spec[idx] = phi[idx] * wy;
            }
        }
    }

    let mut ex = ex_spec;
    idst_rows(&mut ex, grid_w, grid_h, &mut planner);
    idct_cols(&mut ex, grid_w, grid_h, &mut planner);

    let mut ey = ey_spec;
    idct_rows(&mut ey, grid_w, grid_h, &mut planner);
    idst_cols(&mut ey, grid_w, grid_h, &mut planner);

    (ex, ey)
}

pub struct DensityField<'a> {
    pub x: &'a [f64],
    pub y: &'a [f64],
    pub grid_w: usize,
    pub grid_h: usize,
}

/// Interpolate the field at each cell, weighted by fractional bin overlap.
pub fn compute_density_gradient(
    cell_x: &[f64],
    cell_y: &[f64],
    field: DensityField<'_>,
    grad_x: &mut [f64],
    grad_y: &mut [f64],
) {
    let DensityField {
        x: field_x,
        y: field_y,
        grid_w,
        grid_h,
    } = field;
    for i in 0..cell_x.len() {
        let (x_lo, x_hi, y_lo, y_hi, bx_lo, bx_hi, by_lo, by_hi) =
            cell_bin_overlap(cell_x[i], cell_y[i], grid_w, grid_h);

        let mut fx_total = 0.0;
        let mut fy_total = 0.0;
        let mut w_total = 0.0;

        for by in by_lo..by_hi {
            for bx in bx_lo..bx_hi {
                let w = bin_overlap_area(x_lo, x_hi, y_lo, y_hi, bx, by);
                if w > 0.0 {
                    let idx = by * grid_w + bx;
                    fx_total += w * field_x[idx];
                    fy_total += w * field_y[idx];
                    w_total += w;
                }
            }
        }

        if w_total > 1e-10 {
            grad_x[i] += fx_total / w_total;
            grad_y[i] += fy_total / w_total;
        }
    }
}

fn dct2_2d(data: &mut [f64], w: usize, h: usize, planner: &mut DctPlanner<f64>) {
    let dct_row = planner.plan_dct2(w);
    for row in 0..h {
        let start = row * w;
        dct_row.process_dct2(&mut data[start..start + w]);
    }

    let dct_col = planner.plan_dct2(h);
    let mut col_buf = vec![0.0; h];
    for col in 0..w {
        for row in 0..h {
            col_buf[row] = data[row * w + col];
        }
        dct_col.process_dct2(&mut col_buf);
        for row in 0..h {
            data[row * w + col] = col_buf[row];
        }
    }
}

fn idct_rows(data: &mut [f64], w: usize, h: usize, planner: &mut DctPlanner<f64>) {
    let idct = planner.plan_dct3(w);
    for row in 0..h {
        let start = row * w;
        idct.process_dct3(&mut data[start..start + w]);
    }
}

fn idct_cols(data: &mut [f64], w: usize, h: usize, planner: &mut DctPlanner<f64>) {
    let idct = planner.plan_dct3(h);
    let mut col_buf = vec![0.0; h];
    for col in 0..w {
        for row in 0..h {
            col_buf[row] = data[row * w + col];
        }
        idct.process_dct3(&mut col_buf);
        for row in 0..h {
            data[row * w + col] = col_buf[row];
        }
    }
}

fn idst_rows(data: &mut [f64], w: usize, h: usize, planner: &mut DctPlanner<f64>) {
    let idst = planner.plan_dst3(w);
    for row in 0..h {
        let start = row * w;
        idst.process_dst3(&mut data[start..start + w]);
    }
}

fn idst_cols(data: &mut [f64], w: usize, h: usize, planner: &mut DctPlanner<f64>) {
    let idst = planner.plan_dst3(h);
    let mut col_buf = vec![0.0; h];
    for col in 0..w {
        for row in 0..h {
            col_buf[row] = data[row * w + col];
        }
        idst.process_dst3(&mut col_buf);
        for row in 0..h {
            data[row * w + col] = col_buf[row];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn density_map_single_cell() {
        let x = vec![4.0];
        let y = vec![4.0];
        let map = compute_concrete_density(&x, &y, 8, 8);

        let peak_idx = 4 * 8 + 4;
        let peak = map[peak_idx];
        assert!(peak > 0.0, "Peak density should be positive: {}", peak);
    }

    #[test]
    fn overlap_zero_for_spread() {
        let x = vec![1.0, 3.0, 5.0, 7.0];
        let y = vec![1.0, 3.0, 5.0, 7.0];
        let density = compute_concrete_density(&x, &y, 8, 8);
        let overlap = compute_overlap(&density);
        assert!(
            overlap < 0.01,
            "Spread cells should have near-zero overlap: {}",
            overlap
        );
    }

    #[test]
    fn overlap_positive_for_clustered() {
        // Centered on one bin, so all area lands there.
        let x = vec![4.5, 4.5, 4.5, 4.5, 4.5, 4.5, 4.5, 4.5];
        let y = vec![4.5, 4.5, 4.5, 4.5, 4.5, 4.5, 4.5, 4.5];
        let density = compute_concrete_density(&x, &y, 8, 8);
        let overlap = compute_overlap(&density);
        assert!(
            overlap > 0.0,
            "Clustered cells should have positive overlap: {}",
            overlap
        );
    }

    #[test]
    fn density_field_finite_values() {
        let x = vec![2.0, 6.0, 4.0];
        let y = vec![2.0, 6.0, 4.0];
        let density = compute_concrete_density(&x, &y, 8, 8);
        let (fx, fy) = compute_density_field(&density, 8, 8, 1.0);

        for val in fx.iter().chain(fy.iter()) {
            assert!(val.is_finite(), "Field value should be finite: {}", val);
        }
    }

    #[test]
    fn density_gradient_finite() {
        let x = vec![2.0, 6.0, 4.0];
        let y = vec![2.0, 6.0, 4.0];
        let density = compute_concrete_density(&x, &y, 8, 8);
        let (fx, fy) = compute_density_field(&density, 8, 8, 1.0);

        let mut gx = vec![0.0; 3];
        let mut gy = vec![0.0; 3];
        compute_density_gradient(
            &x,
            &y,
            DensityField {
                x: &fx,
                y: &fy,
                grid_w: 8,
                grid_h: 8,
            },
            &mut gx,
            &mut gy,
        );

        for g in gx.iter().chain(gy.iter()) {
            assert!(g.is_finite(), "Gradient should be finite: {}", g);
        }
    }
}
