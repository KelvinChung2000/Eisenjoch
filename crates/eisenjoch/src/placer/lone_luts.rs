//! Moves each LUT that sits alone on an xN5LUT to the faster, empty xN6LUT of its eighth.

use crate::chipdb::{BelId, Loc};
use crate::common::PlaceStrength;
use crate::context::xc7_lut::{LutBel, LUT_CELL_TYPE};
use crate::context::Context;
use crate::netlist::CellId;

/// Every LUT found alone on an xN5LUT ends in exactly one of the counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoneLutStats {
    pub moved: usize,
    /// Drives the xN5FF of its eighth, which only the xN5LUT reaches inside the slice.
    pub feeds_second_ff: usize,
    /// Locked, or tied to cells that have no free BEL one position lower.
    pub blocked: usize,
    /// The slice rules reject the xN6LUT.
    pub illegal: usize,
}

struct LoneLut {
    cell: CellId,
    six: BelId,
    second_ff: Option<BelId>,
}

fn lone_luts(ctx: &Context) -> Vec<LoneLut> {
    let lut_type = ctx.id(LUT_CELL_TYPE);
    ctx.design
        .iter_alive_cells()
        .filter(|(_, info)| info.cell_type == lut_type)
        .filter_map(|(cell, info)| {
            let loc = ctx.chipdb().bel_loc(info.bel?);
            if LutBel::of_z(loc.z) == LutBel::Six {
                return None;
            }
            let six = ctx.bel_by_location(Loc::new(loc.x, loc.y, LutBel::Five.partner_z(loc.z)))?;
            ctx.bel(six).is_available().then(|| LoneLut {
                cell,
                six,
                second_ff: ctx.bel_by_location(Loc::new(loc.x, loc.y, loc.z + 2)),
            })
        })
        .collect()
}

fn drives_bel(ctx: &Context, cell: CellId, bel: BelId) -> bool {
    ctx.design.cell(cell).ports().iter().any(|(&port, data)| {
        data.net().is_some_and(|net| {
            let net = ctx.design.net(net);
            net.driver()
                .is_some_and(|driver| driver.cell == cell && driver.port == port)
                && net
                    .users()
                    .iter()
                    .any(|user| ctx.design.cell(user.cell).bel == Some(bel))
        })
    })
}

fn rebind(ctx: &mut Context, cells: &[(CellId, BelId, PlaceStrength)]) {
    for &(cell, ..) in cells {
        let bel = ctx.design.cell(cell).bel.expect("a rebound cell is placed");
        ctx.unbind_bel(bel);
    }
    for &(cell, bel, strength) in cells {
        assert!(
            ctx.bind_bel(bel, cell, strength),
            "a rebound cell finds its BEL free"
        );
    }
}

/// Leaves every cell on its tile, so wirelength and distance-based delays do not change.
pub fn move_lone_luts(ctx: &mut Context) -> LoneLutStats {
    let mut stats = LoneLutStats::default();
    for lone in lone_luts(ctx) {
        let clustered = ctx.design.cell(lone.cell).cluster;
        if clustered.is_none()
            && lone
                .second_ff
                .is_some_and(|ff| drives_bel(ctx, lone.cell, ff))
        {
            stats.feeds_second_ff += 1;
            continue;
        }
        let placement = match clustered {
            Some(root) if root != lone.cell => None,
            Some(root) => ctx.cluster_placement(root, lone.six),
            None => Some(vec![(lone.cell, lone.six)]),
        };
        let Some(after) = placement.filter(|after| {
            after.iter().all(|&(cell, bel)| {
                ctx.design.cell(cell).bel_strength <= PlaceStrength::Strong
                    && ctx
                        .conflicting_bel_cell(bel)
                        .is_none_or(|other| after.iter().any(|&(member, _)| member == other))
                    && ctx
                        .bel(bel)
                        .is_valid_for_cell_type(ctx.design.cell(cell).cell_type)
            })
        }) else {
            stats.blocked += 1;
            continue;
        };
        let before: Vec<(CellId, BelId, PlaceStrength)> = after
            .iter()
            .map(|&(cell, _)| {
                let info = ctx.design.cell(cell);
                (
                    cell,
                    info.bel.expect("cluster members are placed"),
                    info.bel_strength,
                )
            })
            .collect();
        let after: Vec<(CellId, BelId, PlaceStrength)> = after
            .iter()
            .zip(&before)
            .map(|(&(cell, bel), &(.., strength))| (cell, bel, strength))
            .collect();
        rebind(ctx, &after);
        let legal = before
            .iter()
            .chain(&after)
            .all(|&(_, bel, _)| ctx.is_bel_location_valid(bel));
        if legal {
            stats.moved += 1;
        } else {
            rebind(ctx, &before);
            stats.illegal += 1;
        }
    }
    stats
}
