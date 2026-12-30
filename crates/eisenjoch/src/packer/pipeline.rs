use std::num::NonZeroU32;
use std::sync::Arc;

use super::carry_outputs::separate_carry_outputs;
use super::linked::pack_linked_cells;
use super::site_joins::{join_linked_users, SharedDriver};
use super::{cgra, fabulous, passes, PackOptions, PackerError};
use crate::context::{
    shared_wire_rule, Context, ContextLayoutError, FabulousPinRules, ModuloSharing, Reachability,
    SiteLinks, SiteRouter, XILINX_UARCH,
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
        XILINX_UARCH => {
            passes::remove_nextpnr_iobs(ctx);
            let shared = shared_wire_rule(ctx);
            let site = Arc::new(SiteRouter::new(ctx));
            ctx.set_site_router(Arc::clone(&site));
            ctx.set_validity_check(Arc::new(move |ctx: &Context, bel| {
                shared(ctx, bel) && site.is_valid(ctx, bel)
            }));
            let moved = separate_carry_outputs(ctx);
            let links = ctx.site_links().expect("the site router is set");
            let packing = pack_linked_cells(ctx, &links)?;
            let joined = join_linked_users(ctx, &links, SharedDriver::JoinsAnyUser);
            log::info!("Moved {moved} carries, joined {joined} pairs, {packing:?}");
            return Ok(());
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

/// Install the FABulous `isBelLocationValid`: modulo sharing on a multi-context
/// fabric, the pin flag rules and routability. Errors when a cell port has no
/// BEL pin or the context layout rejects the minII.
fn install_fabulous_validity(ctx: &mut Context, options: &PackOptions) -> Result<(), PackerError> {
    cgra::check_bel_pins(ctx)?;
    let sharing = modulo_sharing(ctx, options)?;
    let pins = FabulousPinRules::new(ctx);
    let reach = Reachability::new();
    ctx.set_validity_check(Arc::new(move |ctx: &Context, bel| {
        sharing.as_ref().is_none_or(|s| s.is_valid(ctx, bel))
            && pins.is_valid(ctx, bel)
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
