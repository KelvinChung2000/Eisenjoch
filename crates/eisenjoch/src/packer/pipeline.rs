use std::sync::Arc;

use crate::context::{shared_wire_rule, site_routing_rule, Context, XILINX_UARCH};
use crate::netlist::{CellId, Cluster};
use crate::plugin::{PackerPlugin, PluginContext};

use super::rules::{get_packing_rules, PackingRule};
use super::tagger::CellTagger;
use super::{fabulous, passes, PackerError};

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

/// The built-in chipdb-driven packer.
pub fn pack_default(ctx: &mut Context) -> Result<(), PackerError> {
    // pack_constants reads the BEL buckets to detect arch-specific types.
    ctx.populate_bel_buckets();

    passes::pack_constants(ctx)?;
    match ctx.chipdb().uarch() {
        fabulous::UARCH => {
            passes::pack_io(ctx)?;
            passes::pack_bufg(ctx)?;
            return fabulous::pack_fabulous(ctx);
        }
        XILINX_UARCH => {
            passes::remove_nextpnr_iobs(ctx)?;
            let shared = shared_wire_rule(ctx);
            let site = site_routing_rule(ctx);
            ctx.set_validity_check(Arc::new(move |ctx: &Context, bel| {
                shared(ctx, bel) && site(ctx, bel)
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

    passes::pack_remaining(ctx)?;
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

    // Two same-type cells in one xc7 SLICE conflict on CE/CLK/RST even at
    // distinct z, because the SLICE input muxes resolve those pins to one node.
    let new_type = ctx.design.cell(new_cell).cell_type;
    if let Some(root_id) = base_cluster {
        if let Some(cluster) = ctx.design.clusters.get(&root_id) {
            for &child_id in &cluster.constr_children {
                let child = ctx.design.cell(child_id);
                if child.constr_x == rule.rel_x
                    && child.constr_y == rule.rel_y
                    && child.constr_abs_z == rule.is_absolute
                    && (child.constr_z == rule.rel_z || child.cell_type == new_type)
                {
                    return false;
                }
            }
        }
    }

    if base_cluster.is_none() {
        // Relative rules leave the root's z free; pinning it to base_z would
        // force every instance of the rule into the same letter slot.
        let base_z = if rule.is_absolute { rule.base_z } else { 0 };
        ctx.design
            .cell_edit(base_cell)
            .set_cluster(Some(base_cell))
            .set_constraints(0, 0, base_z, rule.is_absolute);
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
