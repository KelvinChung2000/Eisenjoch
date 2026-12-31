//! The names of BEL pins for the ports of a cell. Yosys names bit 3 of a bus `P[3]` and the one
//! bit of a 1-bit port `P`, and a device can name the pins `P3` or `P[0]`.

use rustc_hash::{FxHashMap, FxHashSet};

use super::helpers::rename_connected_port;
use super::PackerError;
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::{CellId, NetId};

/// `P3` for bit `P[3]` of a bus.
pub(super) fn bus_bit_pin(port: &str) -> Option<String> {
    let (bus, bit) = port.strip_suffix(']')?.split_once('[')?;
    Some(format!("{bus}{bit}"))
}

/// The pin among `pins` that `port` means, or `None` if the BEL has no such pin.
fn pin_for(ctx: &Context, pins: &FxHashSet<i32>, port: IdString) -> Option<IdString> {
    if pins.contains(&port.index()) {
        return Some(port);
    }
    let name = ctx.name_of(port);
    let pin = bus_bit_pin(name).unwrap_or_else(|| format!("{name}[0]"));
    let pin = ctx.id(&pin);
    pins.contains(&pin.index()).then_some(pin)
}

/// The pins of the first BEL of each type.
#[derive(Default)]
pub(super) struct BelPins(FxHashMap<IdString, FxHashSet<i32>>);

impl BelPins {
    /// The pin of a BEL of `cell_type` that `port` means.
    pub(super) fn pin_for(
        &mut self,
        ctx: &Context,
        cell_type: IdString,
        port: IdString,
    ) -> Option<IdString> {
        let pins = self.0.entry(cell_type);
        let pins = pins.or_insert_with_key(|&bel_type| pins_of(ctx, bel_type));
        pin_for(ctx, pins, port)
    }
}

fn pins_of(ctx: &Context, bel_type: IdString) -> FxHashSet<i32> {
    let bels = ctx.bels_valid_for_cell_type(bel_type);
    let pins = bels
        .first()
        .map(|&bel| ctx.chipdb().bel_info(bel).pins.get());
    pins.into_iter().flatten().map(|pin| pin.name()).collect()
}

/// Give each port the name of the BEL pin that it means. Needs the BEL buckets populated.
pub fn name_ports_as_pins(ctx: &mut Context) {
    let mut pins = BelPins::default();
    let mut renamed: Vec<(CellId, IdString, IdString)> = Vec::new();
    for (cell, info) in ctx.design.iter_alive_cells() {
        for &port in info.ports().keys() {
            let pin = pins.pin_for(ctx, info.cell_type, port);
            if let Some(pin) = pin.filter(|&pin| pin != port) {
                renamed.push((cell, port, pin));
            }
        }
    }
    for (cell, port, pin) in renamed {
        rename_connected_port(ctx, cell, port, pin);
    }
}

/// Errors on the first port of a placeable cell that shares a net with another
/// cell but has no pin on the BELs of the cell's type.
pub(super) fn check_bel_pins(ctx: &Context) -> Result<(), PackerError> {
    for (cell, info) in ctx.design.iter_alive_cells() {
        let Some(&bel) = ctx.bels_valid_for_cell_type(info.cell_type).first() else {
            continue;
        };
        let missing = info.ports().iter().find(|(&port, data)| {
            data.net()
                .is_some_and(|net| net_reaches_another_cell(ctx, net, cell))
                && ctx.bel(bel).pin_wire(port).is_none()
        });
        if let Some((&port, _)) = missing {
            return Err(PackerError::MissingBelPin {
                cell: ctx.cell(cell).name().to_owned(),
                port: ctx.name_of(port).to_owned(),
                bel_type: ctx.chipdb().bel_type(bel).to_owned(),
            });
        }
    }
    Ok(())
}

fn net_reaches_another_cell(ctx: &Context, net: NetId, cell: CellId) -> bool {
    let net = ctx.net(net);
    net.driver()
        .into_iter()
        .chain(net.connected_users())
        .any(|end| end.cell != cell)
}
