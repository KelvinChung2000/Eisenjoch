use std::num::NonZeroU32;
use std::sync::Arc;

use super::site_joins::{join_linked_users, SharedDriver};
use super::{bel_netlist, cgra, clusters, fabulous, passes, PackOptions, PackerError};
use crate::context::{
    shared_wire_rule, Context, ContextLayoutError, FabulousPinRules, ModeRules, ModuloSharing,
    Reachability, SiteLinks, SiteRouter, SoleDriverRules, XILINX_UARCH,
};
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
    let shared_driver = match ctx.chipdb().uarch() {
        fabulous::UARCH => {
            fabulous::remove_pad_buffers(ctx)?;
            passes::pack_bufg(ctx);
            fabulous::pack_fabulous(ctx)?;
            cgra::index_single_bit_ports(ctx);
            install_fabulous_validity(ctx, options)?;
            SharedDriver::JoinsCaptivePin
        }
        _ if has_site_wires(ctx) => {
            passes::remove_nextpnr_iobs(ctx);
            return pack_bel_netlist(ctx);
        }
        _ => {
            passes::pack_io(ctx);
            passes::pack_bufg(ctx);
            ctx.set_validity_check(shared_wire_rule(ctx));
            SharedDriver::JoinsAnyUser
        }
    };
    let joined = join_linked_users(ctx, &SiteLinks::of_tiles(ctx), shared_driver);
    log::info!("Joined {joined} pairs");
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
