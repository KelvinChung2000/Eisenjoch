use std::num::NonZeroU32;
use std::sync::Arc;

use crate::common::IdString;
use crate::context::{
    shared_wire_rule, Context, ContextLayoutError, FabulousPinRules, ModuloSharing, Reachability,
    SiteRouter, XILINX_UARCH,
};
use crate::netlist::{CellId, Cluster};
use crate::plugin::{PackerPlugin, PluginContext};

use super::rules::{get_packing_rules, PackingRule};
use super::tagger::CellTagger;
use super::{cgra, fabulous, passes, PackOptions, PackerError};

/// Pack with `plugin` when given, else with [`pack_default`].
pub fn pack(ctx: &mut Context, plugin: Option<&mut dyn PackerPlugin>) -> Result<(), PackerError> {
    if let Some(plugin) = plugin {
        let (design, chipdb, id_pool) = ctx.packer_parts();
        let mut plugin_ctx = PluginContext::new(design, chipdb, id_pool);
        plugin.pack(&mut plugin_ctx).map_err(PackerError::Plugin)?;
    } else {
        pack_default(ctx)?;
    }
    Ok(())
}

/// [`pack_default_with`] under the default [`PackOptions`].
pub fn pack_default(ctx: &mut Context) -> Result<(), PackerError> {
    pack_default_with(ctx, &PackOptions::default())
}

/// The built-in chipdb-driven packer.
pub fn pack_default_with(ctx: &mut Context, options: &PackOptions) -> Result<(), PackerError> {
    // pack_constants reads the BEL buckets to detect arch-specific types.
    ctx.populate_bel_buckets();

    passes::pack_constants(ctx)?;
    match ctx.chipdb().uarch() {
        fabulous::UARCH => {
            fabulous::remove_pad_buffers(ctx)?;
            passes::pack_bufg(ctx)?;
            fabulous::pack_fabulous(ctx)?;
            cgra::index_single_bit_ports(ctx);
            let joined = cgra::constrain_macros(ctx);
            log::info!("Joined {joined} drivers to CGRA macros");
            return install_fabulous_validity(ctx, options);
        }
        XILINX_UARCH => {
            passes::remove_nextpnr_iobs(ctx)?;
            let shared = shared_wire_rule(ctx);
            let site = Arc::new(SiteRouter::new(ctx));
            ctx.set_site_router(Arc::clone(&site));
            ctx.set_validity_check(Arc::new(move |ctx: &Context, bel| {
                shared(ctx, bel) && site.is_valid(ctx, bel)
            }));
        }
        _ => {
            passes::pack_io(ctx)?;
            passes::pack_bufg(ctx)?;
        }
    }

    let mut tagger = CellTagger::new();
    tagger.tag_all(ctx);

    let rules = get_packing_rules(ctx);

    let mut constrain_count = 0;
    let mut fail_count = 0;

    for rule in &rules {
        let matches: Vec<_> = ctx
            .design
            .iter_alive_nets()
            .filter_map(|(_, net)| {
                let driver = net.driver()?;
                let drv_cell = ctx.design.cell(driver.cell);
                if drv_cell.cell_type != rule.driver.cell_type || driver.port != rule.driver.port {
                    return None;
                }
                let user = net.users().iter().filter(|u| u.is_connected()).find(|u| {
                    let usr_cell = ctx.design.cell(u.cell);
                    usr_cell.cell_type == rule.user.cell_type && u.port == rule.user.port
                })?;
                Some((driver.cell, user.cell))
            })
            .collect();

        for (drv, usr) in matches {
            if tagger.check_packing(ctx, drv, usr).is_err() {
                fail_count += 1;
                continue;
            }
            if apply_packing_rule(ctx, drv, usr, rule) {
                constrain_count += 1;
            }
        }
    }

    log::info!(
        "Packed {} pairs, {} failed validation",
        constrain_count,
        fail_count
    );

    Ok(())
}

/// Install the FABulous `isBelLocationValid`: modulo sharing on a multi-context
/// fabric, the pin flag rules and routability. Errors when a cell port has no
/// BEL pin or the context layout rejects the minII.
fn install_fabulous_validity(ctx: &mut Context, options: &PackOptions) -> Result<(), PackerError> {
    cgra::check_bel_pins(ctx)?;
    let extra = ctx
        .chipdb()
        .chip_extra_data()
        .ok_or(PackerError::NoChipExtraData)?;
    let (contexts, real_bels) = (extra.context as u32, extra.real_bel_count as u32);
    let sharing = match contexts > 1 {
        true => {
            let min_ii = match options.min_ii {
                Some(min_ii) => min_ii,
                None => {
                    let real_bels = NonZeroU32::new(real_bels)
                        .ok_or(ContextLayoutError::NoRealBels { contexts })?;
                    let cells = ctx.design.iter_alive_cells().count() as u32;
                    NonZeroU32::new(cells.div_ceil(real_bels.get())).unwrap_or(NonZeroU32::MIN)
                }
            };
            log::info!("Sharing BELs across {contexts} contexts at minII {min_ii}");
            Some(ModuloSharing::new(ctx, contexts, min_ii)?)
        }
        false => None,
    };
    let pins = FabulousPinRules::new(ctx);
    let reach = Reachability::new();
    ctx.set_validity_check(Arc::new(move |ctx: &Context, bel| {
        sharing.as_ref().is_none_or(|s| s.is_valid(ctx, bel))
            && pins.is_valid(ctx, bel)
            && reach.is_valid(ctx, bel)
    }));
    Ok(())
}

/// Apply a packing rule by creating/extending a cluster.
pub fn apply_packing_rule(
    ctx: &mut Context,
    base_cell: CellId,
    new_cell: CellId,
    rule: &PackingRule,
) -> bool {
    let base_cluster = ctx.design.cell(base_cell).cluster;
    let new_cluster = ctx.design.cell(new_cell).cluster;

    if new_cluster.is_some() {
        return false;
    }

    let new_type = ctx.design.cell(new_cell).cell_type;
    if let Some(root_id) = base_cluster {
        if cluster_has_conflicting_child(ctx, root_id, rule, new_type) {
            return false;
        }
    }

    if base_cluster.is_none() {
        // Pinning a relative rule's root z would force every instance of the
        // rule into the same letter slot.
        let pins_root_z = rule.is_absolute;
        let root_z = if pins_root_z { rule.base_z } else { 0 };
        ctx.design
            .cell_edit(base_cell)
            .set_cluster(Some(base_cell))
            .set_constraints(0, 0, root_z, rule.is_absolute);
        ctx.design
            .clusters
            .entry(base_cell)
            .or_insert(Cluster::new(base_cell));
    }

    let root_id = ctx.design.cell(base_cell).cluster.unwrap();
    ctx.design
        .cell_edit(new_cell)
        .set_cluster(Some(root_id))
        .set_constraints(rule.rel_x, rule.rel_y, rule.rel_z, rule.is_absolute);

    if let Some(cluster) = ctx.design.clusters.get_mut(&root_id) {
        cluster.add_member(new_cell);
        cluster.add_constrained_child(new_cell);
    }

    true
}

/// Two same-type cells in one xc7 SLICE conflict on CE/CLK/RST even at
/// distinct z, because the SLICE input muxes resolve those pins to one node.
fn cluster_has_conflicting_child(
    ctx: &Context,
    root_id: CellId,
    rule: &PackingRule,
    new_type: IdString,
) -> bool {
    let Some(cluster) = ctx.design.clusters.get(&root_id) else {
        return false;
    };
    cluster.constr_children.iter().any(|&child_id| {
        let child = ctx.design.cell(child_id);
        child.constr_x == rule.rel_x
            && child.constr_y == rule.rel_y
            && child.constr_abs_z == rule.is_absolute
            && (child.constr_z == rule.rel_z || child.cell_type == new_type)
    })
}
