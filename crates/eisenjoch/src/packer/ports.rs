//! The top-level ports, for which the frontend makes pseudo-buffers. A buffer of the device takes
//! the place of one. Where synthesis inserts the buffers and pads, the pseudo-buffers go.

use super::bel_pins::BelPins;
use super::{passes, PackerError, PadFault};
use crate::context::Context;
use crate::frontend::IO_CELL_PREFIX;
use crate::netlist::{CellId, CellPin};

/// Retype every pseudo-buffer as the port buffer of the device, or delete it if the packages of
/// the device have pads. Fails if a port reaches no pad and only the netlist shows the pads.
pub(super) fn pack_ports(ctx: &mut Context) -> Result<(), PackerError> {
    if ctx.device().port_buffer().is_some() {
        passes::pack_io(ctx);
        return Ok(());
    }
    if ctx.pads_have_a_name_only()? {
        for buffer in passes::nextpnr_iobs(ctx) {
            pad_peer(ctx, buffer)?;
        }
    }
    if ctx.device().has_sites() || ctx.package_names().next().is_some() {
        passes::remove_nextpnr_iobs(ctx);
    }
    Ok(())
}

/// The IO cell whose pad shares a net with the pseudo-buffer `buffer`. The pad is the port that no
/// pin of the BEL has.
///
/// Fails when a net of the buffer reaches a BEL pin, the pads of two cells, or no pad. Needs the BEL
/// buckets populated.
pub(crate) fn pad_peer(ctx: &Context, buffer: CellId) -> Result<CellId, PackerError> {
    let cell = ctx.design.cell(buffer);
    let port = ctx
        .name_of(cell.name)
        .trim_start_matches(IO_CELL_PREFIX)
        .to_owned();
    let fault = |fault| PackerError::TopLevelPort {
        port: port.clone(),
        fault,
    };
    let mut bel_pins = BelPins::default();
    let mut peer: Option<CellPin> = None;
    for net in cell.ports().keys().filter_map(|&name| cell.port_net(name)) {
        let net = ctx.design.net(net);
        let pins = net.driver().into_iter().chain(net.users().iter().copied());
        for pin in pins.filter(|pin| pin.is_connected() && pin.cell != buffer) {
            let cell_type = ctx.design.cell(pin.cell).cell_type;
            let is_pad =
                ctx.has_bel_type(cell_type) && bel_pins.pin_for(ctx, cell_type, pin.port).is_none();
            if !is_pad {
                return Err(fault(PadFault::NotPad(ctx.pin_name(pin))));
            }
            match peer {
                Some(found) if found.cell != pin.cell => {
                    return Err(fault(PadFault::TwoPads(
                        ctx.pin_name(found),
                        ctx.pin_name(pin),
                    )));
                }
                _ => peer = Some(pin),
            }
        }
    }
    let peer = peer.ok_or_else(|| fault(PadFault::NoPad))?;
    Ok(peer.cell)
}
