use std::sync::Arc;

use super::logic_cells::{self, Sources};
use super::{bel_netlist, bel_pins, bel_requests, clusters, passes, ports};
use super::{PackOptions, PackerError};
use crate::context::{
    shared_wire_rule, Context, ModeRules, ModuloSharing, Reachability, SiteRouter, SoleDriverRules,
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

/// The built-in chipdb-driven packer. Each pass acts on a fact of the device, and does nothing on a
/// device without it.
pub fn pack_default_with(ctx: &mut Context, options: &PackOptions) -> Result<(), PackerError> {
    ctx.populate_bel_buckets();
    passes::pack_constants(ctx);
    ports::pack_ports(ctx)?;
    passes::pack_clock_buffers(ctx);
    pack_logic_cells(ctx)?;
    if ctx.device().has_sites() {
        bel_netlist::pack(ctx)?;
    }
    bel_pins::name_ports_as_pins(ctx);
    install_rules(ctx, options)?;
    clusters::cluster_by_connections(ctx)
}

fn pack_logic_cells(ctx: &mut Context) -> Result<(), PackerError> {
    let logic_cells = ctx.logic_cells().to_vec();
    let sources = Sources::new(&logic_cells);
    let mut requests = bel_requests::take(ctx, &sources)?;
    logic_cells::pack(ctx, &sources, &mut requests)?;
    bel_requests::bind(ctx, requests)?;
    logic_cells::drive_far_constants(ctx, &logic_cells)
}

fn install_rules(ctx: &mut Context, options: &PackOptions) -> Result<(), PackerError> {
    if ctx.device().has_sparse_switches() {
        bel_pins::check_bel_pins(ctx)?;
        return install_path_rules(ctx, options);
    }
    install_wire_rules(ctx);
    Ok(())
}

/// What the packer sets on the context beside the netlist, for a packed design from a file.
pub fn restore_packed_rules(ctx: &mut Context) {
    if ctx.device().has_sites() {
        bel_netlist::drive_from_pads(ctx);
    }
    if !ctx.device().has_sparse_switches() {
        install_wire_rules(ctx);
    }
}

/// Install the validity check of a device whose switches reach each BEL pin, by the wires that BEL
/// pins share, and the pip rule if the chip database has the wires inside its sites.
fn install_wire_rules(ctx: &mut Context) {
    let shared = shared_wire_rule(ctx);
    if !ctx.device().has_sites() {
        ctx.set_validity_check(shared);
        return;
    }
    let modes = ModeRules::new(ctx);
    let site = Arc::new(SiteRouter::new(ctx));
    ctx.set_site_router(Arc::clone(&site));
    ctx.set_validity_check(Arc::new(move |ctx: &Context, bel| {
        shared(ctx, bel) && modes.is_valid(ctx, bel) && site.is_valid(ctx, bel)
    }));
}

/// Install the validity check of a device with sparse switches: modulo sharing between its
/// contexts, one net for each wire and sole driver, and a path for each net. Errors when the
/// context layout rejects the minII.
fn install_path_rules(ctx: &mut Context, options: &PackOptions) -> Result<(), PackerError> {
    let sharing = modulo_sharing(ctx, options)?;
    let sole_drivers = SoleDriverRules::new(ctx);
    let reach = Reachability::new();
    ctx.set_validity_check(Arc::new(move |ctx: &Context, bel| {
        sharing.as_ref().is_none_or(|s| s.is_valid(ctx, bel))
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
    let Some(contexts) = ctx.contexts().map(|contexts| contexts.count) else {
        return Ok(None);
    };
    let min_ii = options.min_ii.unwrap_or_else(|| {
        let cells = ctx.design.iter_alive_cells().count() as u32;
        ModuloSharing::lowest_min_ii(ctx, contexts, cells)
    });
    log::debug!("Sharing BELs across {contexts} contexts at minII {min_ii}");
    Ok(Some(ModuloSharing::new(ctx, contexts, min_ii)?))
}
