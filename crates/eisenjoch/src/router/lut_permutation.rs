//! The fixup of LUT input permutations. A routed LUT permutation pip makes tile input `from` carry
//! the net of LUT input `to`. The fixup moves each LUT input to the pin its net arrives on, names
//! the logical pins it carries in `X_ORIG_PORT_<pin>` and swaps in the identity pip of `from`. An
//! input without `X_ORIG_PORT` carries its own name, as Eisenjoch's packer writes none.

use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::FxHashMap;
use thiserror::Error;

use crate::chipdb::{Direction, EveryArc, PipId, WireId};
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;
use crate::netlist::{CellId, NetId, PortType, Property};
use crate::output::routed_json::{pip_name, wire_name};
use crate::packer::helpers::{connect_port, disconnect_port};
use crate::router::net::add_to_tree;

/// The attribute that names the logical pins which LUT input `port` carries.
pub fn orig_port_attr(port: &str) -> String {
    format!("X_ORIG_PORT_{port}")
}

/// A LUT input by its place in the INIT order, counted from zero.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct LutPin(pub u8);

impl LutPin {
    pub fn index(self) -> usize {
        usize::from(self.0)
    }
}

/// One routed perm pip: tile input `from` drives LUT input `to` with `net`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Permutation {
    pub from: LutPin,
    pub to: LutPin,
    pub net: NetId,
}

/// The net on each input of one LUT cell and its `X_ORIG_PORT` attribute, in INIT order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LutInputs {
    pub nets: Vec<Option<NetId>>,
    pub orig_ports: Vec<Option<String>>,
}

impl LutInputs {
    pub fn unconnected(width: usize) -> Self {
        Self {
            nets: vec![None; width],
            orig_ports: vec![None; width],
        }
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PermuteError {
    #[error("tile input {} carries logical pins on nets {first:?} and {second:?}", .from.0)]
    SplitTileInput {
        from: LutPin,
        first: NetId,
        second: NetId,
    },
    #[error("input {} holds net {held:?}, but the permutation pip through it routes net {routed:?}", .pin.0)]
    InputOnAnotherNet {
        pin: LutPin,
        held: NetId,
        routed: NetId,
    },
}

/// `lut`, whose inputs are `ports`, after the routed `permutations` of its slot. Each `from` takes the net of the `to`
/// inputs this cell connects and names them in `X_ORIG_PORT`. Every other `from` or `to` input is
/// left unconnected and the rest keep their net. Fails when a `from` or `to` input holds a net no
/// permutation into it routes, or when one `from` carries inputs on two nets.
pub fn permute(
    lut: &LutInputs,
    ports: &[String],
    permutations: &[Permutation],
) -> Result<LutInputs, PermuteError> {
    check_inputs_are_routed(lut, permutations)?;
    let mut to_by_from: BTreeMap<LutPin, BTreeSet<LutPin>> = BTreeMap::new();
    let mut permuted = lut.clone();
    for permutation in permutations {
        to_by_from
            .entry(permutation.from)
            .or_default()
            .insert(permutation.to);
        for pin in [permutation.from, permutation.to] {
            permuted.nets[pin.index()] = None;
            permuted.orig_ports[pin.index()] = None;
        }
    }
    for (from, to) in to_by_from {
        let connected: Vec<(LutPin, NetId)> = to
            .into_iter()
            .filter_map(|to| lut.nets[to.index()].map(|net| (to, net)))
            .collect();
        let Some(&(_, net)) = connected.first() else {
            continue;
        };
        if let Some(&(_, second)) = connected.iter().find(|&&(_, other)| other != net) {
            return Err(PermuteError::SplitTileInput {
                from,
                first: net,
                second,
            });
        }
        let orig_ports: Vec<String> = connected
            .iter()
            .map(|&(to, _)| {
                lut.orig_ports[to.index()]
                    .clone()
                    .unwrap_or_else(|| ports[to.index()].clone())
            })
            .collect();
        permuted.nets[from.index()] = Some(net);
        permuted.orig_ports[from.index()] = Some(orig_ports.join(" "));
    }
    Ok(permuted)
}

fn check_inputs_are_routed(
    lut: &LutInputs,
    permutations: &[Permutation],
) -> Result<(), PermuteError> {
    let touched: BTreeSet<LutPin> = permutations.iter().flat_map(|p| [p.from, p.to]).collect();
    for pin in touched {
        let Some(held) = lut.nets[pin.index()] else {
            continue;
        };
        let into = permutations.iter().filter(|p| p.to == pin);
        if into.clone().any(|p| p.net == held) {
            continue;
        }
        let through = into
            .chain(permutations.iter().filter(|p| p.from == pin))
            .next()
            .expect("a touched pin is the from or to of a permutation");
        return Err(PermuteError::InputOnAnotherNet {
            pin,
            held,
            routed: through.net,
        });
    }
    Ok(())
}

#[derive(Debug, Error)]
pub enum LutPermutationError {
    #[error("LUT {cell}: tile input {from} carries logical pins on nets {first} and {second}. A tile input carries one net, so the routing is corrupt; reroute the design.")]
    SplitTileInput {
        cell: String,
        from: String,
        first: String,
        second: String,
    },
    #[error("LUT {cell} input {pin} holds net {held}, but the permutation pip through {pin} routes net {routed}. Route every net on the LUT's inputs together.")]
    InputOnAnotherNet {
        cell: String,
        pin: String,
        held: String,
        routed: String,
    },
    #[error("Cell {cell} sinks the LUT permutation pip {pip} on port {port}, not on {expected}. Only LUT inputs may end a permutation pip.")]
    NotLutInput {
        cell: String,
        pip: String,
        port: String,
        expected: String,
    },
    #[error(
        "Attribute {attr} of LUT {cell} is not a string. Give X_ORIG_PORT attributes as strings."
    )]
    OrigPortNotString { cell: String, attr: String },
    #[error("Net {net} routes onward from the LUT input wire {wire}. A LUT input wire is a sink; reroute the design.")]
    RoutesThroughLutInput { net: String, wire: String },
    #[error(
        "Tile input {from} of pip {pip} has no identity permutation pip. Regenerate the chipdb."
    )]
    NoIdentityPip { pip: String, from: String },
    #[error(
        "Net {net} needs the LUT input wire {wire}, which net {owner} holds. Reroute the design."
    )]
    WireTaken {
        net: String,
        wire: String,
        owner: String,
    },
}

/// What [`fixup_lut_permutations`] found and replaced.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LutPermutationFixup {
    /// LUTs with an input routed through a permutation pip, identity or not.
    pub luts: usize,
    /// Non-identity permutation pips swapped for an identity pip.
    pub replaced_pips: usize,
}

struct RoutedPermutation {
    pip: PipId,
    permutation: Permutation,
    strength: PlaceStrength,
}

/// The routed permutation pips into the LUTs of one slot, whose inputs are `ports`.
struct RoutedSlot {
    ports: Vec<String>,
    routed: Vec<RoutedPermutation>,
}

type RoutedSlots = BTreeMap<(i32, u16), RoutedSlot>;

/// Apply [`permute`] to every LUT reached through a LUT permutation pip, and replace each
/// non-identity perm pip by the identity pip of its tile input. A second call changes nothing.
pub fn fixup_lut_permutations(
    ctx: &mut Context,
) -> Result<LutPermutationFixup, LutPermutationError> {
    let slots = routed_slots(ctx);
    let sinks = lut_input_sinks(ctx, &slots);
    let mut fixup = LutPermutationFixup::default();
    for RoutedSlot { ports, routed } in slots.values() {
        let luts = slot_luts(ctx, &sinks, ports, routed)?;
        let permutations: Vec<Permutation> = routed.iter().map(|r| r.permutation).collect();
        let plans = luts
            .into_iter()
            .map(|cell| {
                let current = lut_inputs(ctx, cell, ports)?;
                let permuted = permute(&current, ports, &permutations)
                    .map_err(|error| permute_error(ctx, cell, ports, &error))?;
                Ok((cell, current, permuted))
            })
            .collect::<Result<Vec<_>, LutPermutationError>>()?;
        fixup.replaced_pips += replace_with_identity_pips(ctx, ports, routed)?;
        fixup.luts += plans.len();
        rewire(ctx, ports, &plans);
    }
    Ok(fixup)
}

fn permute_error(
    ctx: &Context,
    cell: CellId,
    ports: &[String],
    error: &PermuteError,
) -> LutPermutationError {
    let port = |pin: LutPin| ports[pin.index()].clone();
    let cell = ctx.cell(cell).name().to_owned();
    let net = |net: NetId| ctx.net(net).name().to_owned();
    match *error {
        PermuteError::SplitTileInput {
            from,
            first,
            second,
        } => LutPermutationError::SplitTileInput {
            cell,
            from: port(from),
            first: net(first),
            second: net(second),
        },
        PermuteError::InputOnAnotherNet { pin, held, routed } => {
            LutPermutationError::InputOnAnotherNet {
                cell,
                pin: port(pin),
                held: net(held),
                routed: net(routed),
            }
        }
    }
}

fn routed_slots(ctx: &Context) -> RoutedSlots {
    let chipdb = ctx.chipdb();
    let device = ctx.device();
    let mut slots = RoutedSlots::new();
    for (net, info) in ctx.design.iter_alive_nets() {
        for binding in info.wires.values() {
            let Some(pip) = binding.pip else {
                continue;
            };
            let Some(decoded) = device.permutation(chipdb, pip) else {
                continue;
            };
            let slot = slots
                .entry((pip.tile(), decoded.slot))
                .or_insert_with(|| RoutedSlot {
                    ports: slot_ports(ctx, pip.tile(), decoded.slot),
                    routed: Vec::new(),
                });
            slot.routed.push(RoutedPermutation {
                pip,
                permutation: Permutation {
                    from: LutPin(decoded.from),
                    to: LutPin(decoded.to),
                    net,
                },
                strength: binding.strength,
            });
        }
    }
    for slot in slots.values_mut() {
        slot.routed.sort_by_key(|r| r.permutation);
    }
    slots
}

fn slot_ports(ctx: &Context, tile: i32, slot: u16) -> Vec<String> {
    let device = ctx.device();
    let cell_type = device.tile(ctx.chipdb(), tile).slots[usize::from(slot)].cell_type;
    let lut = device.lut(cell_type).expect("a slot holds a LUT type");
    lut.inputs()
        .iter()
        .map(|&port| ctx.name_of(port).to_owned())
        .collect()
}

fn lut_input_sinks(
    ctx: &Context,
    slots: &RoutedSlots,
) -> FxHashMap<WireId, Vec<(CellId, IdString)>> {
    let nets: BTreeSet<NetId> = slots
        .values()
        .flat_map(|slot| &slot.routed)
        .map(|r| r.permutation.net)
        .collect();
    let mut sinks: FxHashMap<WireId, Vec<(CellId, IdString)>> = FxHashMap::default();
    for net in nets {
        for user in ctx.net(net).users().iter().filter(|user| user.is_valid()) {
            let Some(bel) = ctx.cell(user.cell).bel() else {
                continue;
            };
            if let Some(wire) = bel.pin_wire(user.port) {
                sinks
                    .entry(wire.id())
                    .or_default()
                    .push((user.cell, user.port));
            }
        }
    }
    sinks
}

fn slot_luts(
    ctx: &Context,
    sinks: &FxHashMap<WireId, Vec<(CellId, IdString)>>,
    ports: &[String],
    routed: &[RoutedPermutation],
) -> Result<BTreeSet<CellId>, LutPermutationError> {
    let chipdb = ctx.chipdb();
    let mut luts = BTreeSet::new();
    for r in routed {
        let input = chipdb.canonical_wire(chipdb.pip_dst_wire(r.pip));
        for &(cell, port) in sinks.get(&input).into_iter().flatten() {
            if ctx.device().uses_write_port(ctx, cell) {
                continue;
            }
            let expected = &ports[r.permutation.to.index()];
            if ctx.name_of(port) != expected {
                return Err(LutPermutationError::NotLutInput {
                    cell: ctx.cell(cell).name().to_owned(),
                    pip: pip_name(ctx, r.pip),
                    port: ctx.name_of(port).to_owned(),
                    expected: expected.clone(),
                });
            }
            luts.insert(cell);
        }
    }
    Ok(luts)
}

fn lut_inputs(
    ctx: &Context,
    cell: CellId,
    ports: &[String],
) -> Result<LutInputs, LutPermutationError> {
    let info = ctx.design.cell(cell);
    let mut inputs = LutInputs::unconnected(ports.len());
    for (i, port) in ports.iter().enumerate() {
        inputs.nets[i] = info.port_net(ctx.id(port));
        let attr = orig_port_attr(port);
        inputs.orig_ports[i] = match info.attrs.get(&ctx.id(&attr)) {
            None => None,
            Some(Property::String(orig_port)) => Some(orig_port.clone()),
            Some(_) => {
                return Err(LutPermutationError::OrigPortNotString {
                    cell: ctx.name_of(info.name).to_owned(),
                    attr,
                })
            }
        };
    }
    Ok(inputs)
}

fn replace_with_identity_pips(
    ctx: &mut Context,
    ports: &[String],
    routed: &[RoutedPermutation],
) -> Result<usize, LutPermutationError> {
    let moved: Vec<&RoutedPermutation> = routed
        .iter()
        .filter(|r| r.permutation.from != r.permutation.to)
        .collect();
    for r in &moved {
        let input = ctx.chipdb().pip_dst_wire(r.pip);
        let chipdb = ctx.chipdb();
        let onward = ctx
            .net(r.permutation.net)
            .wires()
            .values()
            .filter_map(|binding| binding.pip)
            .any(|pip| chipdb.pip_src_wire(pip) == input);
        if onward {
            return Err(LutPermutationError::RoutesThroughLutInput {
                net: ctx.net(r.permutation.net).name().to_owned(),
                wire: wire_name(ctx, input),
            });
        }
        ctx.unbind_pip(r.pip);
        ctx.unbind_wire(input);
        ctx.design.net_edit(r.permutation.net).remove_wire(input);
    }
    for r in &moved {
        let identity = identity_pip(ctx, r).ok_or_else(|| LutPermutationError::NoIdentityPip {
            pip: pip_name(ctx, r.pip),
            from: ports[r.permutation.from.index()].clone(),
        })?;
        let input = ctx.chipdb().pip_dst_wire(identity);
        if ctx.net(r.permutation.net).wires().contains_key(&input) {
            continue;
        }
        if let Some((owner, _)) = ctx.wire_binding(input) {
            return Err(LutPermutationError::WireTaken {
                net: ctx.net(r.permutation.net).name().to_owned(),
                wire: wire_name(ctx, input),
                owner: ctx.net(owner).name().to_owned(),
            });
        }
        add_to_tree(ctx, r.permutation.net, input, Some(identity), r.strength);
    }
    Ok(moved.len())
}

fn identity_pip(ctx: &Context, r: &RoutedPermutation) -> Option<PipId> {
    let chipdb = ctx.chipdb();
    let device = ctx.device();
    let slot = device
        .permutation(chipdb, r.pip)
        .expect("a routed permutation is a LUT permutation pip")
        .slot;
    let is_identity = |pip: &PipId| {
        pip.tile() == r.pip.tile()
            && device.permutation(chipdb, *pip).is_some_and(|decoded| {
                decoded.slot == slot
                    && decoded.is_identity()
                    && decoded.from == r.permutation.from.0
            })
    };
    let graph = chipdb.routing_graph();
    let source = graph.node(chipdb.pip_src_wire(r.pip));
    let siblings = graph.expand(Direction::Downhill, source, &EveryArc);
    siblings.map(|arc| arc.pip).filter(is_identity).last()
}

fn rewire(ctx: &mut Context, ports: &[String], plans: &[(CellId, LutInputs, LutInputs)]) {
    for (cell, current, permuted) in plans {
        for (i, port) in ports.iter().enumerate() {
            if current.nets[i] != permuted.nets[i] && current.nets[i].is_some() {
                let port = ctx.id(port);
                disconnect_port(ctx, *cell, port);
            }
        }
    }
    for (cell, current, permuted) in plans {
        for (i, name) in ports.iter().enumerate() {
            let port = ctx.id(name);
            if let (true, Some(net)) = (current.nets[i] != permuted.nets[i], permuted.nets[i]) {
                if ctx.design.cell(*cell).port_type(port).is_none() {
                    ctx.design.cell_edit(*cell).add_port(port, PortType::In);
                }
                connect_port(ctx, *cell, port, net);
            }
            if current.orig_ports[i] != permuted.orig_ports[i] {
                let attr = ctx.id(&orig_port_attr(name));
                let attrs = &mut ctx.design.cell_mut(*cell).attrs;
                match &permuted.orig_ports[i] {
                    Some(orig_port) => attrs.insert(attr, Property::String(orig_port.clone())),
                    None => attrs.remove(&attr),
                };
            }
        }
    }
}
