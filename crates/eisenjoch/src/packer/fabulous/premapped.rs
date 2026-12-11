//! FABULOUS_LC instances a technology mapper already wrote as the LC's HDL module, as fabmap does.
//! Their parameters are BelMap keys and reach the FASM writer unchanged. Ports take the BEL pin
//! names the himbaechel_db exporter gives, so vector bit `I[k]` is pin `Ik` and `UserCLK` is `CLK`.
//! A mapper ties every unused pin to a constant, and no constant reaches Ci or CLK, so a constant
//! tie on a pin the LC's configuration does not read is dropped.

use rustc_hash::FxHashSet;

use super::{GND_NET, I0MUX_FEATURE, LC_TYPE, VCC_NET};
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::{CellId, Property};
use crate::packer::helpers::{connect_port, disconnect_port};
use crate::packer::PackerError;

pub(super) const LC_HDL_TYPES: [&str; 2] = ["LUT4c_frame_config", "LUT4c_frame_config_dffesr"];
const USER_CLOCK_PORT: &str = "UserCLK";
const CLOCK_PIN: &str = "CLK";

/// Retype each cell in `cells` as FABULOUS_LC on BEL pin names. Fails on a port no FABULOUS_LC
/// pin takes, such as a configuration port, or on a chipdb without a FABULOUS_LC BEL.
pub(super) fn adopt_premapped_lcs(ctx: &mut Context, cells: &[CellId]) -> Result<(), PackerError> {
    if cells.is_empty() {
        return Ok(());
    }
    let lc_pins = lc_pin_names(ctx)?;
    for &cell in cells {
        rename_ports(ctx, cell, &lc_pins)?;
        let lc_type = ctx.id(LC_TYPE);
        ctx.design.cell_edit(cell).set_type(lc_type);
        drop_unread_constant_ties(ctx, cell);
    }
    Ok(())
}

fn lc_pin_names(ctx: &Context) -> Result<FxHashSet<IdString>, PackerError> {
    let chipdb = ctx.chipdb();
    let bel = chipdb
        .bels()
        .find(|&bel| chipdb.bel_type(bel) == LC_TYPE)
        .ok_or_else(|| {
            PackerError::Generic(format!(
                "The chipdb has no {LC_TYPE} BEL for pre-mapped {} cells. Export it with the FABulous himbaechel_db plugin.",
                LC_HDL_TYPES.join(" and ")
            ))
        })?;
    Ok(chipdb
        .bel_info(bel)
        .pins
        .get()
        .iter()
        .filter_map(|pin| chipdb.constid_str(chipdb.bel_pin_fields(pin).0))
        .map(|name| ctx.id(name))
        .collect())
}

fn bel_pin_name(port: &str) -> String {
    if port == USER_CLOCK_PORT {
        return CLOCK_PIN.to_owned();
    }
    match port.strip_suffix(']').and_then(|port| port.split_once('[')) {
        Some((base, bit)) => format!("{base}{bit}"),
        None => port.to_owned(),
    }
}

fn rename_ports(
    ctx: &mut Context,
    cell: CellId,
    lc_pins: &FxHashSet<IdString>,
) -> Result<(), PackerError> {
    let ports: Vec<IdString> = ctx.design.cell(cell).ports().keys().copied().collect();
    for port in ports {
        let pin = ctx.id(&bel_pin_name(ctx.name_of(port)));
        let info = ctx.design.cell(cell);
        let fault = if !lc_pins.contains(&pin) {
            Some("which no FABULOUS_LC pin takes. Give configuration bits as BelMap parameters")
        } else if pin != port && info.ports().contains_key(&pin) {
            Some("whose BEL pin the cell also connects by name")
        } else {
            None
        };
        if let Some(fault) = fault {
            return Err(PackerError::Generic(format!(
                "Pre-mapped LC {} has port {}, {fault}.",
                ctx.name_of(info.name),
                ctx.name_of(port)
            )));
        }
        if pin != port {
            let net = info.port_net(port);
            disconnect_port(ctx, cell, port);
            ctx.design.cell_edit(cell).rename_port(port, pin);
            if let Some(net) = net {
                connect_port(ctx, cell, pin, net);
            }
        }
    }
    Ok(())
}

fn drop_unread_constant_ties(ctx: &mut Context, cell: CellId) {
    let info = ctx.design.cell(cell);
    let enabled = |key: &str| info.params.get(&ctx.id(key)).and_then(Property::as_int) == Some(1);
    let (registered, selects_carry) = (enabled("FF"), enabled(I0MUX_FEATURE));
    let carry_out_read = info.port_net(ctx.id("Co")).is_some_and(|net| {
        ctx.design
            .net(net)
            .users()
            .iter()
            .any(|user| user.is_connected())
    });
    let unread = [
        (CLOCK_PIN, !registered),
        ("EN", !registered),
        ("SR", !registered),
        ("I0", selects_carry),
        ("Ci", !selects_carry && !carry_out_read),
    ];
    let constants = [GND_NET, VCC_NET].map(|name| ctx.design.net_by_name(ctx.id(name)));
    let tied: Vec<IdString> = unread
        .into_iter()
        .filter(|&(_, unread)| unread)
        .map(|(pin, _)| ctx.id(pin))
        .filter(|&pin| {
            info.port_net(pin)
                .is_some_and(|net| constants.contains(&Some(net)))
        })
        .collect();
    for pin in tied {
        disconnect_port(ctx, cell, pin);
    }
}
