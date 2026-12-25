use crate::context::Context;

const HOT_REGION_DENSITY: f64 = 0.5;

#[derive(Debug, Clone)]
pub struct DensityReport {
    /// Fraction of BELs occupied, 0.0 to 1.0.
    pub max_density: f64,
    pub avg_density: f64,
    /// Top-left tile of the densest region.
    pub hotspot: (i32, i32),
    /// Regions above 50% density.
    pub hot_regions: usize,
    /// `(x, y, density)` of each region above 50%.
    pub grid: Vec<(i32, i32, f64)>,
}

/// Fraction of BELs occupied in each `window` x `window` tile region.
pub fn placement_density(ctx: &Context, window: i32) -> DensityReport {
    let chipdb = ctx.chipdb();
    let (width, height) = (chipdb.width(), chipdb.height());
    let tile_capacity: Vec<u32> = (0..width * height)
        .map(|tile| chipdb.tile_type(tile).bels.get().len() as u32)
        .collect();
    let mut tile_placed = vec![0; tile_capacity.len()];
    for bel in ctx
        .design
        .iter_alive_cells()
        .filter_map(|(_, cell)| cell.bel)
    {
        tile_placed[bel.tile() as usize] += 1;
    }
    compute_sliding_window_density(&tile_placed, &tile_capacity, width, height, window)
}

/// `tile_placed` and `tile_capacity` count placed cells and BELs per tile,
/// indexed `y * grid_w + x`.
pub fn compute_sliding_window_density(
    tile_placed: &[u32],
    tile_capacity: &[u32],
    grid_w: i32,
    grid_h: i32,
    window: i32,
) -> DensityReport {
    let mut max_density = 0.0;
    let mut density_sum = 0.0;
    let mut regions = 0u32;
    let mut hotspot = (0, 0);
    let mut grid = Vec::new();

    let step = (window / 2).max(1) as usize;
    for wy in (0..grid_h).step_by(step) {
        for wx in (0..grid_w).step_by(step) {
            let mut placed = 0;
            let mut capacity = 0;
            for y in wy..(wy + window).min(grid_h) {
                for x in wx..(wx + window).min(grid_w) {
                    let tile = (y * grid_w + x) as usize;
                    placed += tile_placed[tile];
                    capacity += tile_capacity[tile];
                }
            }
            if capacity == 0 {
                continue;
            }
            let density = f64::from(placed) / f64::from(capacity);
            density_sum += density;
            regions += 1;
            if density > max_density {
                max_density = density;
                hotspot = (wx, wy);
            }
            if density > HOT_REGION_DENSITY {
                grid.push((wx, wy, density));
            }
        }
    }

    DensityReport {
        max_density,
        avg_density: if regions > 0 {
            density_sum / f64::from(regions)
        } else {
            0.0
        },
        hotspot,
        hot_regions: grid.len(),
        grid,
    }
}
