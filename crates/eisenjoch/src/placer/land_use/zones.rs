use crate::common::IdString;
use crate::context::Context;
use crate::placer::PlacerError;

use super::config::LutSites;

pub(super) const MAX_RESOURCES: usize = 8;

/// The BEL buckets that the movable rows occupy. Each bucket is one land-use resource.
pub(super) struct Resources {
    pub buckets: Vec<IdString>,
}

impl Resources {
    pub fn index_of(&mut self, bucket: IdString) -> Result<usize, PlacerError> {
        if let Some(r) = self.buckets.iter().position(|&b| b == bucket) {
            return Ok(r);
        }
        if self.buckets.len() == MAX_RESOURCES {
            return Err(PlacerError::PlacementFailed(format!(
                "land_use supports at most {MAX_RESOURCES} BEL buckets among movable cells"
            )));
        }
        self.buckets.push(bucket);
        Ok(self.buckets.len() - 1)
    }

    pub fn len(&self) -> usize {
        self.buckets.len()
    }
}

/// The resources a row occupies, one unit each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Demand(u8);

impl Demand {
    pub fn contains(self, r: usize) -> bool {
        self.0 & (1 << r) != 0
    }

    /// Fails when `r` is already present: the Sinkhorn projection is exact only for 0/1 demand.
    pub fn add(&mut self, r: usize) -> Result<(), String> {
        if self.contains(r) {
            return Err(format!("resource {r} demanded twice by one row"));
        }
        self.0 |= 1 << r;
        Ok(())
    }

    pub fn iter(self) -> impl Iterator<Item = usize> {
        (0..MAX_RESOURCES).filter(move |&r| self.contains(r))
    }
}

/// Free BELs per tile and resource, laid out `[tile * k + r]` with `tile = y * width + x`.
pub(super) struct TileCapacity {
    pub width: usize,
    pub height: usize,
    pub k: usize,
    pub cap: Vec<f64>,
}

impl TileCapacity {
    pub fn build(ctx: &Context, resources: &Resources, lut_sites: LutSites) -> Self {
        let width = ctx.chipdb().width() as usize;
        let height = ctx.chipdb().height() as usize;
        let k = resources.len();
        let mut cap = vec![0.0; width * height * k];
        for (r, &bucket) in resources.buckets.iter().enumerate() {
            for &bel in ctx.bucket_bel_list(bucket).iter() {
                let view = ctx.bel(bel);
                if !view.is_available() || !lut_sites.admits(view.name()) {
                    continue;
                }
                let loc = view.loc();
                cap[(loc.y as usize * width + loc.x as usize) * k + r] += 1.0;
            }
        }
        Self {
            width,
            height,
            k,
            cap,
        }
    }
}

/// A grid of `zw x zh` tile zones with summed capacity and separable centroids:
/// one capacity-weighted x per zone column and one y per zone row.
pub(super) struct ZoneLevel {
    pub zw: usize,
    pub zh: usize,
    pub nx: usize,
    pub ny: usize,
    pub k: usize,
    pub cap: Vec<f64>,
    pub col_x: Vec<f64>,
    pub row_y: Vec<f64>,
}

impl ZoneLevel {
    pub fn build(tiles: &TileCapacity, zw: usize, zh: usize) -> Self {
        let k = tiles.k;
        let nx = tiles.width.div_ceil(zw);
        let ny = tiles.height.div_ceil(zh);
        let mut cap = vec![0.0; nx * ny * k];
        let mut col_moment = vec![0.0; nx];
        let mut col_mass = vec![0.0; nx];
        let mut row_moment = vec![0.0; ny];
        let mut row_mass = vec![0.0; ny];
        for y in 0..tiles.height {
            for x in 0..tiles.width {
                let t = y * tiles.width + x;
                let z = (y / zh) * nx + x / zw;
                let mut total = 0.0;
                for r in 0..k {
                    cap[z * k + r] += tiles.cap[t * k + r];
                    total += tiles.cap[t * k + r];
                }
                col_moment[x / zw] += total * x as f64;
                col_mass[x / zw] += total;
                row_moment[y / zh] += total * y as f64;
                row_mass[y / zh] += total;
            }
        }
        let centroid = |moment: &[f64], mass: &[f64], size: usize, extent: usize| -> Vec<f64> {
            (0..mass.len())
                .map(|i| {
                    if mass[i] > 0.0 {
                        moment[i] / mass[i]
                    } else {
                        let hi = ((i + 1) * size).min(extent);
                        (i * size + hi - 1) as f64 / 2.0
                    }
                })
                .collect()
        };
        Self {
            zw,
            zh,
            nx,
            ny,
            k,
            col_x: centroid(&col_moment, &col_mass, zw, tiles.width),
            row_y: centroid(&row_moment, &row_mass, zh, tiles.height),
            cap,
        }
    }

    pub fn zones(&self) -> usize {
        self.nx * self.ny
    }

    pub fn zone(&self, zx: usize, zy: usize) -> u32 {
        (zy * self.nx + zx) as u32
    }

    pub fn coords(&self, z: u32) -> (usize, usize) {
        (z as usize % self.nx, z as usize / self.nx)
    }

    pub fn zone_of_tile(&self, x: i32, y: i32) -> (usize, usize) {
        (x as usize / self.zw, y as usize / self.zh)
    }

    pub fn hosts(&self, z: u32, demand: Demand) -> bool {
        demand
            .iter()
            .all(|r| self.cap[z as usize * self.k + r] > 0.0)
    }

    pub fn demand_capacity(&self, z: u32, demand: Demand) -> f64 {
        demand
            .iter()
            .map(|r| self.cap[z as usize * self.k + r])
            .sum()
    }
}
