//! `CO[i]` and `O[i]` of an xc7 `CARRY4` leave the slice through one output multiplexer. When
//! both have users outside the chain, the carry comes back from the letter above, where
//! `O[i+1] = CO[i] ^ S[i+1]`.

use super::helpers::{connect_port, disconnect_port};
use super::GND_NET;
use crate::context::{Context, LUT_CELL_TYPE};
use crate::netlist::{CellId, CellPin, NetId, PortType, Property};

const CARRY_TYPE: &str = "CARRY4";
const CASCADE_IN: &str = "CIN";
const LETTERS: usize = 4;
const XOR_INIT: &str = "0110";

/// One bit of a carry chain.
#[derive(Clone, Copy)]
struct Letter {
    carry: CellId,
    index: usize,
}

/// Move the users of each `CO[i]` that shares its output multiplexer with a used `O[i]`. Returns
/// the number of carries moved.
pub(super) fn separate_carry_outputs(ctx: &mut Context) -> usize {
    let carry_type = ctx.id(CARRY_TYPE);
    let cells = ctx.design.iter_alive_cells();
    let carries = cells.filter(|(_, info)| info.cell_type == carry_type);
    let mut carries: Vec<CellId> = carries.map(|(cell, _)| cell).collect();
    carries.sort_unstable();
    let letters = |carry| (0..LETTERS).map(move |index| Letter { carry, index });
    let mut pending: Vec<Letter> = carries.into_iter().flat_map(letters).collect();
    let mut moved = 0;
    while let Some(letter) = pending.pop() {
        if let Some(above) = separate(ctx, letter) {
            pending.push(above);
            moved += 1;
        }
    }
    moved
}

fn net_on(ctx: &Context, cell: CellId, port: &str) -> Option<NetId> {
    ctx.design.cell(cell).port_net(ctx.id(port))
}

/// The letter that the moved users now read, or `None` when the outputs do not compete.
fn separate(ctx: &mut Context, letter: Letter) -> Option<Letter> {
    let carry_out = net_on(ctx, letter.carry, &format!("CO{}", letter.index))?;
    let sum = net_on(ctx, letter.carry, &format!("O{}", letter.index))?;
    ctx.net(sum).connected_users().next()?;
    let is_cascade = |ctx: &Context, user: &CellPin| {
        ctx.cell(user.cell).cell_type() == CARRY_TYPE && ctx.name_of(user.port) == CASCADE_IN
    };
    let users = ctx.net(carry_out).connected_users();
    let (cascades, leaving): (Vec<_>, Vec<_>) = users.partition(|user| is_cascade(ctx, user));
    if leaving.is_empty() {
        return None;
    }
    let name = format!("{}$CO{}", ctx.cell(letter.carry).name(), letter.index);
    let (above, copy) = if letter.index + 1 < LETTERS {
        let above = Letter {
            index: letter.index + 1,
            ..letter
        };
        (above, carry_below(ctx, &name, above))
    } else if let Some(next) = cascades.first() {
        let above = Letter {
            carry: next.cell,
            index: 0,
        };
        (above, carry_below(ctx, &name, above))
    } else {
        let carry = extend_chain(ctx, &name, carry_out);
        let above = Letter { carry, index: 0 };
        (above, sum_net(ctx, above))
    };
    for user in leaving {
        disconnect_port(ctx, user.cell, user.port);
        connect_port(ctx, user.cell, user.port, copy);
    }
    Some(above)
}

fn add_port(ctx: &mut Context, cell: CellId, port: &str, direction: PortType, net: NetId) {
    let port = ctx.id(port);
    ctx.design.cell_edit(cell).add_port(port, direction);
    connect_port(ctx, cell, port, net);
}

/// The net of `O` of `letter`, added when the output is open.
fn sum_net(ctx: &mut Context, letter: Letter) -> NetId {
    let port = format!("O{}", letter.index);
    net_on(ctx, letter.carry, &port).unwrap_or_else(|| {
        let name = format!("{}${port}", ctx.cell(letter.carry).name());
        let net = ctx.design.add_net(ctx.id(&name));
        add_port(ctx, letter.carry, &port, PortType::Out, net);
        net
    })
}

/// The carry into `letter`, from a LUT.
fn carry_below(ctx: &mut Context, name: &str, letter: Letter) -> NetId {
    let select = net_on(ctx, letter.carry, &format!("S{}", letter.index));
    let select = select.expect("every S pin of a used CARRY4 letter is connected");
    let sum = sum_net(ctx, letter);
    let (name, init) = (ctx.id(name), ctx.id("INIT"));
    let lut = ctx.design.add_cell(name, ctx.id(LUT_CELL_TYPE));
    let xor = Property::BitVector(XOR_INIT.to_owned());
    ctx.design.cell_edit(lut).set_param(init, xor);
    add_port(ctx, lut, "A1", PortType::In, sum);
    add_port(ctx, lut, "A2", PortType::In, select);
    let carry = ctx.design.add_net(name);
    add_port(ctx, lut, "O6", PortType::Out, carry);
    carry
}

/// A `CARRY4` above the top of a chain. Its S pins are 0, so its `O[0]` is `carry_in`.
fn extend_chain(ctx: &mut Context, name: &str, carry_in: NetId) -> CellId {
    let ground = ctx.design.net_by_name(ctx.id(GND_NET));
    let ground = ground.expect("pack_constants adds the constant nets");
    let carry = ctx.design.add_cell(ctx.id(name), ctx.id(CARRY_TYPE));
    add_port(ctx, carry, CASCADE_IN, PortType::In, carry_in);
    add_port(ctx, carry, "S0", PortType::In, ground);
    carry
}
