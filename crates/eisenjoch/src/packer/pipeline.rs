use std::num::NonZeroU32;
use std::sync::Arc;

use super::helpers::{join_cluster, start_cluster, ClusterOffset};
use super::rules::{get_packing_rules, PackingRule};
use super::tagger::CellTagger;
use super::{bel_netlist, cgra, clusters, fabulous, passes, PackOptions, PackerError};
use crate::context::{
    shared_wire_rule, Context, ContextLayoutError, FabulousPinRules, ModeRules, ModuloSharing,
    Reachability, SiteRouter, SoleDriverRules, XILINX_UARCH,
};
use crate::netlist::CellId;
use crate::plugin::{PackerPlugin, PluginContext};

/// Pack with `plugin` when given, else with [`pack_default`].
pub fn pack(ctx: &mut Context, plugin: Option<&mut dyn PackerPlugin>) -> Result<(), PackerError> {
    let Some(plugin) = plugin else {
        return pack_default(ctx);
    };
    plugin.pack(&mut PluginContext {
        design: &mut ctx.design,
        chipdb: &ctx.chipdb,
        id_pool: &ctx.id_pool,
    })?;
    Ok(())
}

/// [`pack_default_with`] under the default [`PackOptions`].
pub fn pack_default(ctx: &mut Context) -> Result<(), PackerError> {
    pack_default_with(ctx, &PackOptions::default())
}

/// The built-in chipdb-driven packer.
pub fn pack_default_with(ctx: &mut Context, options: &PackOptions) -> Result<(), PackerError> {
    ctx.populate_bel_buckets();
    passes::pack_constants(ctx);
    match ctx.chipdb().uarch() {
        fabulous::UARCH => {
            fabulous::remove_pad_buffers(ctx)?;
            passes::pack_bufg(ctx);
            fabulous::pack_fabulous(ctx)?;
            cgra::index_single_bit_ports(ctx);
            let joined = cgra::constrain_macros(ctx);
            log::debug!("Joined {joined} drivers to CGRA macros");
            return install_fabulous_validity(ctx, options);
        }
        _ if has_site_wires(ctx) => {
            passes::remove_nextpnr_iobs(ctx);
            return pack_bel_netlist(ctx);
        }
        _ => {
            passes::pack_io(ctx);
            passes::pack_bufg(ctx);
        }
    }
    let rules = get_packing_rules(ctx);
    cluster_by_rules(ctx, &rules);
    Ok(())
}

fn has_site_wires(ctx: &Context) -> bool {
    ctx.chipdb().uarch() == XILINX_UARCH
}

/// Pack a netlist whose cells are BELs already, by the wiring of the chip database alone.
fn pack_bel_netlist(ctx: &mut Context) -> Result<(), PackerError> {
    bel_netlist::choose_bel_types(ctx)?;
    bel_netlist::check_bel_types(ctx)?;
    ctx.check_timing_variants()?;
    bel_netlist::name_bus_pins(ctx);
    bel_netlist::choose_package(ctx)?;
    bel_netlist::direct_pads(ctx);
    let removed = bel_netlist::remove_feed_throughs(ctx);
    log::debug!("Removed {removed} feed-through cells");
    install_site_rules(ctx);
    clusters::cluster_by_connections(ctx)
}

/// What the packer sets on the context beside the netlist, for a packed design from a file.
pub fn restore_packed_rules(ctx: &mut Context) {
    if has_site_wires(ctx) {
        bel_netlist::drive_from_pads(ctx);
        install_site_rules(ctx);
    }
}

/// Install the validity check and the pip rule of a device whose chip database has the wires
/// inside its sites.
fn install_site_rules(ctx: &mut Context) {
    let shared = shared_wire_rule(ctx);
    let modes = ModeRules::new(ctx);
    let site = Arc::new(SiteRouter::new(ctx));
    ctx.set_site_router(Arc::clone(&site));
    ctx.set_validity_check(Arc::new(move |ctx: &Context, bel| {
        shared(ctx, bel) && modes.is_valid(ctx, bel) && site.is_valid(ctx, bel)
    }));
}

fn cluster_by_rules(ctx: &mut Context, rules: &[PackingRule]) {
    let tagger = CellTagger::new(ctx);
    let mut constrained = 0;
    let mut refused = 0;
    for rule in rules {
        for (driver, user) in rule_matches(ctx, rule) {
            if !tagger.may_pack(ctx, driver, user) {
                refused += 1;
            } else if apply_packing_rule(ctx, driver, user, rule) {
                constrained += 1;
            }
        }
    }
    log::debug!("Packed {constrained} pairs, {refused} failed validation");
}

/// The driver and the first matching user of each net that `rule` pairs.
fn rule_matches(ctx: &Context, rule: &PackingRule) -> Vec<(CellId, CellId)> {
    ctx.design
        .iter_alive_nets()
        .filter_map(|(net, info)| {
            let driver = info.driver()?;
            if !rule.driver.matches(ctx, driver) {
                return None;
            }
            let user = ctx
                .net(net)
                .connected_users()
                .find(|&user| rule.user.matches(ctx, user))?;
            Some((driver.cell, user.cell))
        })
        .collect()
}

/// Join `new` to the cluster of `base`, which `base` starts when it has none. A relative rule
/// leaves the root's z free, else every instance of the rule would take one letter slot.
fn apply_packing_rule(ctx: &mut Context, base: CellId, new: CellId, rule: &PackingRule) -> bool {
    if ctx.design.cell(new).cluster.is_some() {
        return false;
    }
    let root = if let Some(root) = ctx.design.cell(base).cluster {
        if cluster_has_conflicting_child(ctx, root, rule, new) {
            return false;
        }
        root
    } else {
        let z = if rule.is_absolute { rule.base_z } else { 0 };
        start_cluster(ctx, base, z, rule.is_absolute);
        base
    };
    let offset = ClusterOffset {
        x: rule.rel_x,
        y: rule.rel_y,
        z: rule.rel_z,
        abs_z: rule.is_absolute,
    };
    join_cluster(ctx, root, new, offset);
    true
}

/// Two same-type cells in one xc7 SLICE conflict on CE/CLK/RST even at
/// distinct z, because the SLICE input muxes resolve those pins to one node.
fn cluster_has_conflicting_child(
    ctx: &Context,
    root: CellId,
    rule: &PackingRule,
    new: CellId,
) -> bool {
    let new_type = ctx.design.cell(new).cell_type;
    ctx.design.clusters[&root]
        .constr_children
        .iter()
        .any(|&child| {
            let child = ctx.design.cell(child);
            child.constr_x == rule.rel_x
                && child.constr_y == rule.rel_y
                && child.constr_abs_z == rule.is_absolute
                && (child.constr_z == rule.rel_z || child.cell_type == new_type)
        })
}

/// Install the FABulous `isBelLocationValid`: modulo sharing on a multi-context
/// fabric, the pin flag rules, one net for each sole driver and routability. Errors when a cell port has no
/// BEL pin or the context layout rejects the minII.
fn install_fabulous_validity(ctx: &mut Context, options: &PackOptions) -> Result<(), PackerError> {
    cgra::check_bel_pins(ctx)?;
    let sharing = modulo_sharing(ctx, options)?;
    let pins = FabulousPinRules::new(ctx);
    let sole_drivers = SoleDriverRules::new(ctx);
    let reach = Reachability::new();
    ctx.set_validity_check(Arc::new(move |ctx: &Context, bel| {
        sharing.as_ref().is_none_or(|s| s.is_valid(ctx, bel))
            && pins.is_valid(ctx, bel)
            && sole_drivers.is_valid(ctx, bel)
            && reach.is_valid(ctx, bel)
    }));
    Ok(())
}

/// `None` on a single-context fabric.
fn modulo_sharing(
    ctx: &Context,
    options: &PackOptions,
) -> Result<Option<ModuloSharing>, PackerError> {
    let extra = ctx
        .chipdb()
        .chip_extra_data()
        .ok_or(PackerError::NoChipExtraData)?;
    let contexts = extra.context as u32;
    if contexts <= 1 {
        return Ok(None);
    }
    let min_ii = if let Some(min_ii) = options.min_ii {
        min_ii
    } else {
        let real_bels = NonZeroU32::new(extra.real_bel_count as u32)
            .ok_or(ContextLayoutError::NoRealBels { contexts })?;
        let cells = ctx.design.iter_alive_cells().count() as u32;
        NonZeroU32::new(cells.div_ceil(real_bels.get())).unwrap_or(NonZeroU32::MIN)
    };
    log::debug!("Sharing BELs across {contexts} contexts at minII {min_ii}");
    Ok(Some(ModuloSharing::new(ctx, contexts, min_ii)?))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::common::IdString;
    use crate::context::example_context;
    use crate::netlist::PortType;
    use crate::packer::helpers::connect_port;
    use crate::packer::rules::CellTypePort;

    const LUT_TO_FLOP: [(&str, &str); 2] = [("LUT6", "F"), ("DFF", "D")];
    const FLOP_TO_LUT: [(&str, &str); 2] = [("DFF", "Q"), ("LUT6", "I[0]")];

    fn relative_rule(ctx: &Context, pins: [(&str, &str); 2], rel_z: i32) -> PackingRule {
        let [driver, user] =
            pins.map(|(cell_type, port)| CellTypePort::new(ctx.id(cell_type), ctx.id(port)));
        PackingRule {
            driver,
            user,
            rel_x: 0,
            rel_y: 0,
            rel_z,
            base_z: 0,
            is_base_rule: true,
            is_absolute: false,
        }
    }

    fn connect(ctx: &mut Context, net: &str, pins: &[(CellId, &str, PortType)]) {
        let name = ctx.id(net);
        let net = ctx
            .design
            .net_by_name(name)
            .unwrap_or_else(|| ctx.design.add_net(name));
        for &(cell, port, direction) in pins {
            let port: IdString = ctx.id(port);
            ctx.design.cell_edit(cell).add_port(port, direction);
            connect_port(ctx, cell, port, net);
        }
    }

    fn add_cell(ctx: &mut Context, name: &str, cell_type: &str) -> CellId {
        let (name, cell_type) = (ctx.id(name), ctx.id(cell_type));
        ctx.design.add_cell(name, cell_type)
    }

    fn offset_from(ctx: &Context, root: CellId, cell: CellId) -> Option<i32> {
        (ctx.design.cell(cell).cluster == Some(root)).then(|| ctx.cluster_offset(cell).z)
    }

    #[rstest]
    #[case::next_slot(1, Some(2))]
    #[case::later_slot(3, Some(4))]
    #[case::slot_of_the_root(-1, None)]
    fn a_rule_places_its_user_relative_to_a_driver_inside_the_cluster(
        #[case] flop_to_lut_z: i32,
        #[case] expected: Option<i32>,
    ) {
        let mut ctx = example_context();
        let first = add_cell(&mut ctx, "first", "LUT6");
        let flop = add_cell(&mut ctx, "flop", "DFF");
        let last = add_cell(&mut ctx, "last", "LUT6");
        connect(
            &mut ctx,
            "d",
            &[(first, "F", PortType::Out), (flop, "D", PortType::In)],
        );
        connect(
            &mut ctx,
            "q",
            &[(flop, "Q", PortType::Out), (last, "I[0]", PortType::In)],
        );
        let rules = [
            relative_rule(&ctx, LUT_TO_FLOP, 1),
            relative_rule(&ctx, FLOP_TO_LUT, flop_to_lut_z),
        ];
        cluster_by_rules(&mut ctx, &rules);
        assert_eq!(offset_from(&ctx, first, flop), Some(1));
        assert_eq!(offset_from(&ctx, first, last), expected);
    }

    #[rstest]
    #[case::same_clock("clk_a", Some(2))]
    #[case::another_clock("clk_b", None)]
    fn a_cell_joins_only_a_cluster_whose_members_agree_on_the_tile_clock(
        #[case] last_clock: &str,
        #[case] expected: Option<i32>,
    ) {
        let mut ctx = example_context();
        let first = add_cell(&mut ctx, "first", "DFF");
        let lut = add_cell(&mut ctx, "lut", "LUT6");
        let last = add_cell(&mut ctx, "last", "DFF");
        connect(
            &mut ctx,
            "q",
            &[(first, "Q", PortType::Out), (lut, "I[0]", PortType::In)],
        );
        connect(
            &mut ctx,
            "d",
            &[(lut, "F", PortType::Out), (last, "D", PortType::In)],
        );
        connect(&mut ctx, "clk_a", &[(first, "CLK", PortType::In)]);
        connect(&mut ctx, last_clock, &[(last, "CLK", PortType::In)]);
        let rules = [
            relative_rule(&ctx, FLOP_TO_LUT, 1),
            relative_rule(&ctx, LUT_TO_FLOP, 1),
        ];
        cluster_by_rules(&mut ctx, &rules);
        assert_eq!(offset_from(&ctx, first, lut), Some(1));
        assert_eq!(offset_from(&ctx, first, last), expected);
    }
}
