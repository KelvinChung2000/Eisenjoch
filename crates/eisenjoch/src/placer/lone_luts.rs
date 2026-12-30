//! Moves each LUT that sits alone on a narrow half to the faster, empty wide half of its slot.

use crate::chipdb::BelId;
use crate::common::PlaceStrength;
use crate::context::{Context, LutHalf};
use crate::netlist::CellId;

/// Every LUT found alone on a narrow half ends in exactly one of the counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoneLutStats {
    pub moved: usize,
    /// Drives a register that only the narrow half reaches inside the site.
    pub feeds_own_register: usize,
    /// Locked, or tied to cells that have no free BEL one position lower.
    pub blocked: usize,
    /// The site rules reject the wide half.
    pub illegal: usize,
}

struct LoneLut {
    cell: CellId,
    wide: BelId,
    own_registers: Vec<BelId>,
}

fn lone_luts(ctx: &Context) -> Vec<LoneLut> {
    let device = ctx.device();
    ctx.design
        .iter_alive_cells()
        .filter(|(_, info)| device.lut(info.cell_type).is_some())
        .filter_map(|(cell, info)| {
            let bel = info.bel?;
            let pair = device.lut_bel(ctx.chipdb(), bel)?.pair.as_ref()?;
            let in_tile = |index: i32| BelId::new(bel.tile(), index);
            let wide = in_tile(pair.partner);
            let alone = pair.half == LutHalf::Narrow && ctx.bel(wide).is_available();
            alone.then(|| LoneLut {
                cell,
                wide,
                own_registers: pair.own_registers.iter().copied().map(in_tile).collect(),
            })
        })
        .collect()
}

fn drives_bel(ctx: &Context, cell: CellId, bel: BelId) -> bool {
    ctx.design.cell(cell).ports().iter().any(|(&port, data)| {
        data.net().is_some_and(|net| {
            ctx.design
                .net(net)
                .driver()
                .is_some_and(|driver| driver.cell == cell && driver.port == port)
                && ctx
                    .net(net)
                    .connected_users()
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
                .own_registers
                .iter()
                .any(|&register| drives_bel(ctx, lone.cell, register))
        {
            stats.feeds_own_register += 1;
            continue;
        }
        let placement = match clustered {
            Some(root) if root != lone.cell => None,
            Some(root) => ctx.cluster_placement(root, lone.wide),
            None => Some(vec![(lone.cell, lone.wide)]),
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
