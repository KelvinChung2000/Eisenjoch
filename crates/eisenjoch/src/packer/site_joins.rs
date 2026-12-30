//! Clusters a driver with a user that it can reach without the tile routing, such as a LUT with
//! its flip-flop. Unlike a captive pin, the user also has a routed way in, so a join that breaks
//! a site rule is left out.

use rustc_hash::{FxHashMap, FxHashSet};

use super::helpers::{join_cluster, start_cluster, ClusterOffset};
use crate::chipdb::{BelId, Loc};
use crate::common::{IdString, PlaceStrength};
use crate::context::{BucketPin, Context, SiteLinks};
use crate::netlist::{CellId, CellPin};

/// Which user a driver with several users may join.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SharedDriver {
    JoinsAnyUser,
    /// Only a user whose pin no routing reaches, because the slot of a macro may reach no other.
    JoinsCaptivePin,
}

/// Join each net's driver with the first of its users that a legal site can hold beside it.
/// Returns the number of joins. The context must have its validity check.
pub(super) fn join_linked_users(
    ctx: &mut Context,
    links: &SiteLinks,
    shared_driver: SharedDriver,
) -> usize {
    let mut trial = TrialSites::default();
    let nets = ctx.design.iter_alive_nets();
    let driven: Vec<(CellPin, Vec<CellPin>)> = nets
        .filter_map(|(net, info)| {
            let users = ctx.net(net).connected_users();
            Some((info.driver()?, users.collect()))
        })
        .collect();
    let mut joined = 0;
    for (driver, mut users) in driven {
        if users.len() > 1 && shared_driver == SharedDriver::JoinsCaptivePin {
            users.retain(|&user| links.captive_pins().contains(&BucketPin::of(ctx, user)));
        }
        for user in users {
            if join(ctx, links, &mut trial, driver, user) {
                joined += 1;
                break;
            }
        }
    }
    joined
}

/// Where a cell sits in the cluster of `root`, or would when `root` starts one.
#[derive(Clone, Copy)]
struct Seat {
    root: CellId,
    at: Loc,
}

impl Seat {
    fn of(ctx: &Context, cell: CellId) -> Self {
        let info = ctx.design.cell(cell);
        let root = info.cluster.unwrap_or(cell);
        let at = match cell == root {
            true => Loc::new(0, 0, 0),
            false => Loc::new(info.constr_x, info.constr_y, info.constr_z),
        };
        Self { root, at }
    }
}

fn join(
    ctx: &mut Context,
    links: &SiteLinks,
    trial: &mut TrialSites,
    driver: CellPin,
    user: CellPin,
) -> bool {
    let is_bound = |pin: CellPin| ctx.design.cell(pin.cell).bel.is_some();
    if driver.cell == user.cell || is_bound(driver) || is_bound(user) {
        return false;
    }
    let is_clustered = |pin: CellPin| ctx.design.cell(pin.cell).cluster.is_some();
    let (base, new, sign) = match (is_clustered(driver), is_clustered(user)) {
        (_, false) => (driver.cell, user.cell, 1),
        (false, true) => (user.cell, driver.cell, -1),
        (true, true) => return false,
    };
    let seat = Seat::of(ctx, base);
    let offsets = links.between(BucketPin::of(ctx, driver), BucketPin::of(ctx, user));
    let mut offsets = offsets.map(|link| {
        let Loc { x, y, z } = link.offset;
        let Loc {
            x: x0,
            y: y0,
            z: z0,
        } = seat.at;
        Loc::new(x0 + sign * x, y0 + sign * y, z0 + sign * z)
    });
    let Some(at) = offsets.find(|&at| trial.fits(ctx, seat.root, new, at)) else {
        return false;
    };
    if ctx.design.cell(seat.root).cluster.is_none() {
        start_cluster(ctx, seat.root, 0, false);
    }
    let Loc { x, y, z } = at;
    join_cluster(
        ctx,
        seat.root,
        new,
        ClusterOffset {
            x,
            y,
            z,
            abs_z: false,
        },
    );
    true
}

/// An empty tile with BELs of a bucket, and their slots.
struct TrialTile {
    tile: i32,
    slots: Vec<i32>,
}

/// One [`TrialTile`] of each tile type, by bucket.
#[derive(Default)]
struct TrialSites(FxHashMap<IdString, Vec<TrialTile>>);

fn trial_tiles(ctx: &Context, bucket: IdString) -> Vec<TrialTile> {
    let chipdb = ctx.chipdb();
    let bels = ctx.bucket_bel_list(bucket);
    let mut tile_of_type: FxHashMap<i32, i32> = FxHashMap::default();
    for tile in bels.iter().map(|bel| bel.tile()) {
        let tile_type = chipdb.tile_type_index(tile);
        if !tile_of_type.contains_key(&tile_type) && is_empty(ctx, tile) {
            tile_of_type.insert(tile_type, tile);
        }
    }
    let mut tiles: Vec<i32> = tile_of_type.into_values().collect();
    tiles.sort_unstable();
    let trial = tiles.into_iter().map(|tile| {
        let slots = bels.iter().filter(|bel| bel.tile() == tile);
        let slots = slots.map(|&bel| chipdb.bel_loc(bel).z).collect();
        TrialTile { tile, slots }
    });
    trial.collect()
}

impl TrialSites {
    /// Whether a tile can hold `new` at `at` beside the members of the cluster of `root` that
    /// share its tile.
    fn fits(&mut self, ctx: &mut Context, root: CellId, new: CellId, at: Loc) -> bool {
        let cluster = ctx.design.clusters.get(&root);
        let children = cluster.into_iter().flat_map(|c| &c.constr_children);
        let members = std::iter::once(root).chain(children.copied());
        let beside = members.filter_map(|cell| {
            let Loc { x, y, z } = Seat::of(ctx, cell).at;
            ((x, y) == (at.x, at.y)).then_some((cell, z))
        });
        let row: Vec<(CellId, i32)> = beside.chain([(new, at.z)]).collect();
        let bucket = ctx.resolve_bucket(ctx.design.cell(new).cell_type);
        let tiles = self.0.entry(bucket);
        let tiles = tiles.or_insert_with(|| trial_tiles(ctx, bucket));
        tiles.iter().any(|trial| {
            let mut slots = trial.slots.iter();
            slots.any(|z| holds(ctx, trial.tile, z - at.z, &row))
        })
    }
}

fn is_empty(ctx: &Context, tile: i32) -> bool {
    let bels = ctx.chipdb().tile_type(tile).bels.get().len() as i32;
    (0..bels).all(|index| ctx.bel(BelId::new(tile, index)).is_available())
}

/// Whether the site rules accept every cell of `row` in `tile`, with the root of its cluster in
/// slot `root_z`. The cells are bound only for the check.
fn holds(ctx: &mut Context, tile: i32, root_z: i32, row: &[(CellId, i32)]) -> bool {
    let (x, y) = ctx.chipdb().tile_xy(tile);
    let bels: Option<Vec<BelId>> = row
        .iter()
        .map(|&(cell, z)| ctx.member_bel(cell, Loc::new(x, y, root_z + z)).ok())
        .collect();
    let Some(bels) = bels else {
        return false;
    };
    let mut taken = FxHashSet::default();
    if !bels.iter().all(|&bel| taken.insert(bel)) {
        return false;
    }
    for (&bel, &(cell, _)) in bels.iter().zip(row) {
        assert!(
            ctx.bind_bel(bel, cell, PlaceStrength::Weak),
            "a trial tile is empty"
        );
    }
    let legal = bels.iter().all(|&bel| ctx.is_bel_location_valid(bel));
    for bel in bels {
        ctx.unbind_bel(bel);
    }
    legal
}
