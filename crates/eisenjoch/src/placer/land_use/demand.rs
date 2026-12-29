//! What each movable row takes of the site resources: BELs, and the site inputs that BEL pins
//! compete for.

use std::collections::BTreeSet;

use rustc_hash::FxHashMap;

use crate::chipdb::BelId;
use crate::common::IdString;
use crate::context::{BucketPin, Context, InputPool, SiteInputs};
use crate::netlist::{CellId, NetId};
use crate::placer::{PlacerError, SiteResource};

use super::config::LutSites;
use super::failed;
use super::zones::{Footprint, Resources, RowDemand, TileCapacity};

/// A pool with its free inputs at each tile.
struct FreePool {
    pool: InputPool,
    free: Vec<usize>,
}

impl FreePool {
    fn new(ctx: &Context, inputs: &SiteInputs, pool: InputPool) -> Self {
        let tiles = 0..ctx.chipdb().num_tiles();
        let free = tiles.map(|tile| inputs.free(ctx, tile, &pool)).collect();
        Self { pool, free }
    }

    /// Whether `nets` could overfill the pool in some tile that has inputs of it.
    fn can_run_out(&self, nets: usize) -> bool {
        self.free.iter().any(|&free| free > 0 && free < nets)
    }
}

/// A net that a row brings into a site of the tile `dy` above its root.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct RowInput {
    dy: i32,
    site: u16,
    net: NetId,
}

/// What the rows take of one pool.
struct PoolDemand {
    free: FreePool,
    of_row: Vec<BTreeSet<RowInput>>,
    /// Row inputs that bring in each net.
    sharers: FxHashMap<NetId, usize>,
}

impl PoolDemand {
    fn new(free: FreePool, needs: &[RowNeeds]) -> Self {
        let kinds = &free.pool.kinds;
        let of_row: Vec<BTreeSet<RowInput>> = needs
            .iter()
            .map(|needs| {
                let of_pool = needs.iter().filter(|(kind, _)| kinds.contains(kind));
                of_pool.map(|&(_, input)| input).collect()
            })
            .collect();
        let mut sharers: FxHashMap<NetId, usize> = FxHashMap::default();
        for input in of_row.iter().flatten() {
            *sharers.entry(input.net).or_default() += 1;
        }
        Self {
            free,
            of_row,
            sharers,
        }
    }
}

type RowNeeds = Vec<(BucketPin, RowInput)>;

/// BELs that hold the root of each kind of cluster, tried first for the next one.
#[derive(Default)]
struct ExampleRoots(FxHashMap<IdString, BelId>);

impl ExampleRoots {
    /// Some BELs that the cluster of `root` fits on. Every site of a type has the same inputs,
    /// so any fit tells which inputs the cluster needs.
    fn example_placement(
        &mut self,
        ctx: &Context,
        root: CellId,
        lut_sites: LutSites,
    ) -> Result<Vec<(CellId, BelId)>, PlacerError> {
        let bucket = ctx.resolve_bucket(ctx.design.cell(root).cell_type);
        let known = self.0.get(&bucket).copied();
        let bels = ctx.bucket_bel_list(bucket);
        let admitted = bels.iter().copied();
        let admitted = admitted.filter(|&bel| lut_sites.admits(ctx.bel(bel).name()));
        for bel in known.into_iter().chain(admitted) {
            if let Some(placement) = ctx.cluster_placement(root, bel) {
                self.0.insert(bucket, bel);
                return Ok(placement);
            }
        }
        Err(failed(format!(
            "no BEL of {} fits the cluster of {}",
            ctx.name_of(bucket),
            ctx.name_of(ctx.design.cell(root).name)
        )))
    }
}

fn row_needs(
    ctx: &Context,
    inputs: &SiteInputs,
    rows: &[CellId],
    lut_sites: LutSites,
) -> Result<Vec<RowNeeds>, PlacerError> {
    let mut examples = ExampleRoots::default();
    rows.iter()
        .map(|&root| {
            let placement = examples.example_placement(ctx, root, lut_sites)?;
            let row_of_tile = |tile: i32| ctx.chipdb().tile_xy(tile).1;
            let root_y = row_of_tile(placement[0].1.tile());
            let needs = inputs.needs(ctx, &placement).into_iter();
            let row_needs = needs.map(|need| {
                let input = RowInput {
                    dy: row_of_tile(need.tile) - root_y,
                    site: need.site,
                    net: need.net,
                };
                (need.kind, input)
            });
            Ok(row_needs.collect())
        })
        .collect()
}

/// The demand on every pool that the rows can overfill in some tile.
fn pool_demands(
    ctx: &Context,
    rows: &[CellId],
    lut_sites: LutSites,
) -> Result<Vec<PoolDemand>, PlacerError> {
    let Some(inputs) = ctx.site_inputs() else {
        return Ok(Vec::new());
    };
    let needs = row_needs(ctx, &inputs, rows, lut_sites)?;
    let kinds: BTreeSet<BucketPin> = needs.iter().flatten().map(|&(kind, _)| kind).collect();
    let pools = inputs.pools(&kinds).into_iter();
    let demands = pools.map(|pool| PoolDemand::new(FreePool::new(ctx, &inputs, pool), &needs));
    Ok(demands
        .filter(|demand| demand.free.can_run_out(demand.sharers.len()))
        .collect())
}

pub(super) struct SiteDemand {
    pub resources: Resources,
    pub rows: RowDemand,
    pub tiles: TileCapacity,
}

impl SiteDemand {
    /// `n` row inputs that bring in one net take `1 / n` of a site input each, since they need
    /// only one when they share a site.
    pub(super) fn new(
        ctx: &Context,
        rows: &[CellId],
        lut_sites: LutSites,
    ) -> Result<Self, PlacerError> {
        let pools = pool_demands(ctx, rows, lut_sites)?;
        let mut resources = Resources { items: Vec::new() };
        let mut demand = RowDemand::default();
        for (row, &root) in rows.iter().enumerate() {
            let mut footprint = bels_taken(ctx, root, &mut resources)?;
            for pool in &pools {
                let resource = resources.index_of(SiteResource::Input(pool.free.pool.of))?;
                for input in &pool.of_row[row] {
                    footprint.add(input.dy, resource, 1.0 / pool.sharers[&input.net] as f64);
                }
            }
            demand.push(footprint);
        }
        let free_inputs = |of: BucketPin| -> &[usize] {
            let pool = pools.iter().find(|pool| pool.free.pool.of == of);
            &pool.expect("every input resource has a pool").free.free
        };
        let tiles = TileCapacity::build(ctx, &resources, lut_sites, free_inputs);
        Ok(Self {
            resources,
            rows: demand,
            tiles,
        })
    }
}

fn bels_taken(
    ctx: &Context,
    root: CellId,
    resources: &mut Resources,
) -> Result<Footprint, PlacerError> {
    let mut footprint = Footprint::default();
    let children = ctx.design.clusters.get(&root).into_iter();
    let children = children.flat_map(|cluster| cluster.constr_children.iter().copied());
    for member in std::iter::once(root).chain(children) {
        let offset = ctx.cluster_offset(member);
        if offset.x != 0 {
            return Err(failed(format!(
                "land_use keeps a cluster in one tile column, but {} is {} columns from its root {}",
                ctx.name_of(ctx.design.cell(member).name),
                offset.x,
                ctx.name_of(ctx.design.cell(root).name)
            )));
        }
        let bucket = ctx.resolve_bucket(ctx.design.cell(member).cell_type);
        footprint.add(
            offset.y,
            resources.index_of(SiteResource::Bucket(bucket))?,
            1.0,
        );
    }
    Ok(footprint)
}
