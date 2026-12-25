//! ElectroPlace density field: bin cells by fractional overlap, then solve
//! Poisson spectrally with DCT/DST transforms as upstream `placer_static.cc` does.

use rustdct::DctPlanner;
use std::f64::consts::PI;

#[derive(Clone, Copy)]
pub(super) struct BinGrid {
    pub width: usize,
    pub height: usize,
}

impl BinGrid {
    /// Each bin a unit-area cell centred at `(cx, cy)` touches, with the overlap area.
    fn overlaps(self, cx: f64, cy: f64) -> impl Iterator<Item = (usize, f64)> {
        let (x_lo, x_hi) = (cx - 0.5, cx + 0.5);
        let (y_lo, y_hi) = (cy - 0.5, cy + 0.5);
        let columns = (x_lo.floor() as i32).max(0) as usize..(x_hi.ceil() as usize).min(self.width);
        let rows = (y_lo.floor() as i32).max(0) as usize..(y_hi.ceil() as usize).min(self.height);
        rows.flat_map(move |by| {
            let height = (y_hi.min(by as f64 + 1.0) - y_lo.max(by as f64)).max(0.0);
            columns.clone().map(move |bx| {
                let width = (x_hi.min(bx as f64 + 1.0) - x_lo.max(bx as f64)).max(0.0);
                (by * self.width + bx, width * height)
            })
        })
    }

    /// Each cell has unit area; a bin's density sums its fractional overlaps.
    pub(super) fn density(self, cell_x: &[f64], cell_y: &[f64]) -> Vec<f64> {
        let mut density = vec![0.0; self.width * self.height];
        for (&x, &y) in cell_x.iter().zip(cell_y) {
            for (bin, area) in self.overlaps(x, y) {
                density[bin] += area;
            }
        }
        density
    }

    fn transform_rows(self, data: &mut [f64], mut transform: impl FnMut(&mut [f64])) {
        for row in data.chunks_exact_mut(self.width) {
            transform(row);
        }
    }

    fn transform_columns(self, data: &mut [f64], mut transform: impl FnMut(&mut [f64])) {
        let mut column = vec![0.0; self.height];
        for x in 0..self.width {
            for y in 0..self.height {
                column[y] = data[y * self.width + x];
            }
            transform(&mut column);
            for y in 0..self.height {
                data[y * self.width + x] = column[y];
            }
        }
    }
}

/// `sum(max(0, d - 1)) / sum(d)`; zero when nothing overlaps.
pub(super) fn overlap_ratio(density: &[f64]) -> f64 {
    let total: f64 = density.iter().sum();
    if total < 1e-30 {
        return 0.0;
    }
    let overflow: f64 = density.iter().map(|&d| (d - 1.0).max(0.0)).sum();
    overflow / total
}

pub(super) struct DensityField {
    grid: BinGrid,
    x: Vec<f64>,
    y: Vec<f64>,
}

impl DensityField {
    /// Electric field of the density minus its target.
    pub(super) fn solve(grid: BinGrid, density: &[f64], target_density: f64) -> Self {
        let BinGrid { width, height } = grid;
        let mean_density = density.iter().sum::<f64>() / density.len() as f64;
        let target = target_density * mean_density.max(1e-30);
        let mut rho: Vec<f64> = density.iter().map(|&d| d - target).collect();

        let mut planner = DctPlanner::new();
        let (forward_row, forward_column) = (planner.plan_dct2(width), planner.plan_dct2(height));
        grid.transform_rows(&mut rho, |row| forward_row.process_dct2(row));
        grid.transform_columns(&mut rho, |column| forward_column.process_dct2(column));

        let scale = 4.0 / (width as f64 * height as f64);
        let dc_weight = |k: usize| if k == 0 { 0.5 } else { 1.0 };
        let mut x = vec![0.0; rho.len()];
        let mut y = vec![0.0; rho.len()];
        for ky in 0..height {
            let wy = PI * ky as f64 / height as f64;
            let wy2 = 2.0 * (1.0 - wy.cos());
            for kx in 0..width {
                let wx = PI * kx as f64 / width as f64;
                let wx2 = 2.0 * (1.0 - wx.cos());
                let denom = wx2 + wy2;
                if denom < 1e-30 {
                    continue;
                }
                let bin = ky * width + kx;
                let phi = rho[bin] * (scale * dc_weight(kx) * dc_weight(ky)) / denom;
                x[bin] = phi * wx;
                y[bin] = phi * wy;
            }
        }

        let (cosine_row, sine_column) = (planner.plan_dct3(width), planner.plan_dst3(height));
        let (sine_row, cosine_column) = (planner.plan_dst3(width), planner.plan_dct3(height));
        grid.transform_rows(&mut x, |row| sine_row.process_dst3(row));
        grid.transform_columns(&mut x, |column| cosine_column.process_dct3(column));
        grid.transform_rows(&mut y, |row| cosine_row.process_dct3(row));
        grid.transform_columns(&mut y, |column| sine_column.process_dst3(column));
        Self { grid, x, y }
    }

    /// The field at each cell, weighted by fractional bin overlap.
    pub(super) fn at_cells(&self, cell_x: &[f64], cell_y: &[f64]) -> [Vec<f64>; 2] {
        let (x, y) = cell_x
            .iter()
            .zip(cell_y)
            .map(|(&x, &y)| self.at(x, y))
            .unzip();
        [x, y]
    }

    fn at(&self, cx: f64, cy: f64) -> (f64, f64) {
        let mut x = 0.0;
        let mut y = 0.0;
        let mut total = 0.0;
        for (bin, area) in self.grid.overlaps(cx, cy) {
            if area > 0.0 {
                x += area * self.x[bin];
                y += area * self.y[bin];
                total += area;
            }
        }
        if total > 1e-10 {
            (x / total, y / total)
        } else {
            (0.0, 0.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    const GRID: BinGrid = BinGrid {
        width: 8,
        height: 8,
    };

    #[test]
    fn density_covers_the_bin_under_the_cell() {
        assert!(GRID.density(&[4.0], &[4.0])[4 * 8 + 4] > 0.0);
    }

    #[rstest]
    #[case::spread(&[1.0, 3.0, 5.0, 7.0], false)]
    #[case::stacked_on_one_bin(&[4.5; 8], true)]
    fn overlap_is_positive_only_for_stacked_cells(#[case] diagonal: &[f64], #[case] stacked: bool) {
        let overlap = overlap_ratio(&GRID.density(diagonal, diagonal));
        assert!(overlap >= 0.0);
        assert_eq!(overlap >= 0.01, stacked, "overlap is {overlap}");
    }

    #[test]
    fn field_and_its_value_at_cells_are_finite() {
        let diagonal = [2.0, 6.0, 4.0];
        let field = DensityField::solve(GRID, &GRID.density(&diagonal, &diagonal), 1.0);
        let at_cells = field.at_cells(&diagonal, &diagonal);
        let mut values = field
            .x
            .iter()
            .chain(&field.y)
            .chain(at_cells.iter().flatten());
        assert!(values.all(|value| value.is_finite()));
    }
}
