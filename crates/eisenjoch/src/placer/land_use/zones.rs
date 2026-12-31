use crate::common::IdString;
use crate::context::{Context, SiteRegister};
use crate::placer::PlacerError;

use super::config::LutCapacity;
use super::failed;

pub(super) const MAX_RESOURCES: usize = 8;

/// One land-use resource. `DataInput` is the site input that a register takes when its data pin
/// is driven from outside its cluster. The registers of a site share `per_bel` of them each.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Resource {
    Bucket(IdString),
    DataInput { register: IdString, per_bel: f64 },
}

impl Resource {
    pub(super) fn data_input(register: &SiteRegister) -> Self {
        Self::DataInput {
            register: register.bel_type,
            per_bel: register.inputs_per_bel,
        }
    }

    fn bels_and_share(self) -> (IdString, f64) {
        match self {
            Self::Bucket(bucket) => (bucket, 1.0),
            Self::DataInput { register, per_bel } => (register, per_bel),
        }
    }

    pub(super) fn describe(self, ctx: &Context) -> String {
        match self {
            Self::Bucket(bucket) => ctx.name_of(bucket).to_owned(),
            Self::DataInput { register, .. } => format!("{} data input", ctx.name_of(register)),
        }
    }
}

/// The resources that the movable rows occupy.
pub(super) struct Resources {
    pub items: Vec<Resource>,
}

impl Resources {
    pub(super) fn index_of(&mut self, resource: Resource) -> Result<usize, PlacerError> {
        if let Some(r) = self.items.iter().position(|&item| item == resource) {
            return Ok(r);
        }
        if self.items.len() == MAX_RESOURCES {
            return Err(failed(format!(
                "land_use supports at most {MAX_RESOURCES} resources among movable cells"
            )));
        }
        self.items.push(resource);
        Ok(self.items.len() - 1)
    }

    pub(super) fn len(&self) -> usize {
        self.items.len()
    }
}

/// Units of each resource.
pub(super) type Units = [f64; MAX_RESOURCES];

/// What a row takes in each tile it covers, by tile height above the root's tile.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Footprint(Vec<(i32, Units)>);

impl Footprint {
    pub(super) fn add(&mut self, dy: i32, resource: usize) {
        let at = self.0.iter().position(|&(tile, _)| tile == dy);
        let at = at.unwrap_or_else(|| {
            self.0.push((dy, Units::default()));
            self.0.len() - 1
        });
        self.0[at].1[resource] += 1.0;
    }
}

/// The footprint of every row. Rows with equal footprints share one.
#[derive(Default)]
pub(super) struct RowDemand {
    footprints: Vec<Footprint>,
    of_row: Vec<u32>,
}

impl RowDemand {
    pub(super) fn push(&mut self, footprint: Footprint) {
        let known = self.footprints.iter().position(|f| *f == footprint);
        let id = known.unwrap_or_else(|| {
            self.footprints.push(footprint);
            self.footprints.len() - 1
        });
        self.of_row.push(id as u32);
    }

    pub(super) fn rows(&self) -> usize {
        self.of_row.len()
    }

    /// The demand of `rows`, in that order.
    pub(super) fn select(&self, rows: impl Iterator<Item = usize>) -> Self {
        Self {
            footprints: self.footprints.clone(),
            of_row: rows.map(|row| self.of_row[row]).collect(),
        }
    }

    pub(super) fn footprint_of(&self, row: usize) -> usize {
        self.of_row[row] as usize
    }
}

/// The part of a row's demand that falls in `zone`, for its root in some zone.
#[derive(Clone, Copy, Debug)]
pub(super) struct Load {
    pub zone: u32,
    pub units: Units,
}

/// Per footprint and root zone, the loads of a row there. Empty where no tile can hold the root.
pub(super) struct ZoneLoads {
    zones: usize,
    ptr: Vec<usize>,
    loads: Vec<Load>,
}

impl ZoneLoads {
    pub(super) fn new(
        footprints: usize,
        zones: usize,
        loads_at: impl Fn(usize, u32) -> Vec<Load>,
    ) -> Self {
        let mut ptr = vec![0];
        let mut loads = Vec::new();
        for footprint in 0..footprints {
            for zone in 0..zones as u32 {
                loads.extend(loads_at(footprint, zone));
                ptr.push(loads.len());
            }
        }
        Self { zones, ptr, loads }
    }

    pub(super) fn zones(&self) -> usize {
        self.zones
    }

    pub(super) fn range(&self, footprint: usize, zone: u32) -> std::ops::Range<usize> {
        let at = footprint * self.zones + zone as usize;
        self.ptr[at]..self.ptr[at + 1]
    }

    pub(super) fn of(&self, footprint: usize, zone: u32) -> &[Load] {
        self.span(self.range(footprint, zone))
    }

    pub(super) fn span(&self, range: std::ops::Range<usize>) -> &[Load] {
        &self.loads[range]
    }

    pub(super) fn load(&self, index: u32) -> &Load {
        &self.loads[index as usize]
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
    pub(super) fn build(ctx: &Context, resources: &Resources, lut_capacity: LutCapacity) -> Self {
        let width = ctx.chipdb().width() as usize;
        let height = ctx.chipdb().height() as usize;
        let k = resources.len();
        let mut cap = vec![0.0; width * height * k];
        for (r, resource) in resources.items.iter().enumerate() {
            let (bucket, share) = resource.bels_and_share();
            for &bel in ctx.bucket_bel_list(bucket).iter() {
                let view = ctx.bel(bel);
                if !view.is_available() || !lut_capacity.admits(ctx, bel) {
                    continue;
                }
                let loc = view.loc();
                cap[(loc.y as usize * width + loc.x as usize) * k + r] += share;
            }
        }
        Self {
            width,
            height,
            k,
            cap,
        }
    }

    /// Whether every tile of `footprint` exists and can hold its units, with the root at `(x, y)`.
    fn fits(&self, footprint: &Footprint, x: i32, y: i32) -> bool {
        footprint.0.iter().all(|(dy, units)| {
            let y = y + dy;
            (0..self.height as i32).contains(&y) && {
                let t = y as usize * self.width + x as usize;
                let cap = &self.cap[t * self.k..(t + 1) * self.k];
                cap.iter().zip(units).all(|(cap, unit)| unit <= cap)
            }
        })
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
    pub(super) fn build(tiles: &TileCapacity, zw: usize, zh: usize) -> Self {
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

    pub(super) fn zones(&self) -> usize {
        self.nx * self.ny
    }

    pub(super) fn zone(&self, zx: usize, zy: usize) -> u32 {
        (zy * self.nx + zx) as u32
    }

    pub(super) fn coords(&self, z: u32) -> (usize, usize) {
        (z as usize % self.nx, z as usize / self.nx)
    }

    pub(super) fn centre(&self, z: u32) -> (f64, f64) {
        let (zx, zy) = self.coords(z);
        (self.col_x[zx], self.row_y[zy])
    }

    pub(super) fn zone_of_tile(&self, x: i32, y: i32) -> (usize, usize) {
        (x as usize / self.zw, y as usize / self.zh)
    }

    /// The loads of every footprint. A root is equally likely on each tile of its zone where the
    /// whole footprint fits.
    pub(super) fn loads(&self, tiles: &TileCapacity, demand: &RowDemand) -> ZoneLoads {
        let footprints = &demand.footprints;
        ZoneLoads::new(footprints.len(), self.zones(), |f, zone| {
            self.spread(tiles, &footprints[f], zone)
        })
    }

    fn spread(&self, tiles: &TileCapacity, footprint: &Footprint, zone: u32) -> Vec<Load> {
        let (zx, zy) = self.coords(zone);
        let columns = zx * self.zw..((zx + 1) * self.zw).min(tiles.width);
        let rows = zy * self.zh..((zy + 1) * self.zh).min(tiles.height);
        let roots: Vec<(i32, i32)> = rows
            .flat_map(|y| columns.clone().map(move |x| (x as i32, y as i32)))
            .filter(|&(x, y)| tiles.fits(footprint, x, y))
            .collect();
        let mut loads: Vec<Load> = Vec::new();
        for &(dy, ref units) in &footprint.0 {
            for &(x, y) in &roots {
                let (zx, zy) = self.zone_of_tile(x, y + dy);
                let zone = self.zone(zx, zy);
                let at = loads.iter().position(|load| load.zone == zone);
                let at = at.unwrap_or_else(|| {
                    loads.push(Load {
                        zone,
                        units: Units::default(),
                    });
                    loads.len() - 1
                });
                for (sum, unit) in loads[at].units.iter_mut().zip(units) {
                    *sum += unit;
                }
            }
        }
        for load in &mut loads {
            let tiles = roots.len() as f64;
            load.units.iter_mut().for_each(|sum| *sum /= tiles);
        }
        loads.sort_unstable_by_key(|load| load.zone);
        loads
    }

    /// The capacity for the resources of `loads`, over the zones that they fall in.
    pub(super) fn room(&self, loads: &[Load]) -> f64 {
        let taken = |load: &Load, r: usize| load.units[r] > 0.0;
        loads
            .iter()
            .flat_map(|load| {
                let rs = (0..self.k).filter(move |&r| taken(load, r));
                rs.map(|r| self.cap[load.zone as usize * self.k + r])
            })
            .sum()
    }
}
