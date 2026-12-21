//! Himbächel xilinx `fixup_routing`: a routed LUT permutation pip `A{from} -> A{to}` makes tile
//! input `from` carry the net of LUT input `to`. The fixup moves each LUT input to the pin its net
//! arrives on, names the logical pins it carries in `X_ORIG_PORT_A{from}` and swaps in the identity
//! pip of `from`. An input without `X_ORIG_PORT` carries its own name, as Eisenjoch's packer writes
//! none; upstream `fasm.cc` `get_lut_init` reads such an input as feeding no logical pin.

use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::FxHashMap;
use thiserror::Error;

use crate::chipdb::{PipId, WireId};
use crate::common::{IdString, PlaceStrength};
use crate::context::{lut_permutation_pip, Context, XILINX_UARCH};
use crate::netlist::{CellId, NetId, PortType, Property};
use crate::output::routed_json::{pip_name, wire_name};
use crate::packer::helpers::{connect_port, disconnect_port};

pub const LUT_INPUTS: usize = 6;

/// One of the LUT inputs `A1..A6`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct LutPin(u8);

impl LutPin {
    pub const ALL: [Self; LUT_INPUTS] = [Self(0), Self(1), Self(2), Self(3), Self(4), Self(5)];

    /// The input at zero-based `index`; panics past `A6`.
    pub fn new(index: u8) -> Self {
        assert!(
            usize::from(index) < LUT_INPUTS,
            "LUT input index {index} is not one of A1..A6"
        );
        Self(index)
    }

    pub fn port(self) -> String {
        format!("A{}", self.0 + 1)
    }

    pub fn orig_port_attr(self) -> String {
        format!("X_ORIG_PORT_{}", self.port())
    }

    /// Zero-based, `A1` is 0.
    pub fn index(self) -> usize {
        usize::from(self.0)
    }
}

impl std::fmt::Display for LutPin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.port())
    }
}

/// One routed perm pip: tile input `from` drives LUT input `to` with `net`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Permutation {
    pub from: LutPin,
    pub to: LutPin,
    pub net: NetId,
}

/// The net on each input of one LUT cell and its `X_ORIG_PORT` attribute.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LutInputs {
    pub nets: [Option<NetId>; LUT_INPUTS],
    pub orig_ports: [Option<String>; LUT_INPUTS],
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PermuteError {
    #[error("tile input {from} carries logical pins on nets {first:?} and {second:?}")]
    SplitTileInput {
        from: LutPin,
        first: NetId,
        second: NetId,
    },
    #[error("input {pin} holds net {held:?}, but the permutation pip through {pin} routes net {routed:?}")]
    InputOnAnotherNet {
        pin: LutPin,
        held: NetId,
        routed: NetId,
    },
}

/// `lut` after the routed `permutations` of its eighth. Each `from` takes the net of the `to`
/// inputs this cell connects and names them in `X_ORIG_PORT`, space separated; every other
/// `from` or `to` input is left unconnected and the rest keep their net. Fails when a `from` or
/// `to` input holds a net no permutation into it routes, or when one `from` carries inputs on
/// two nets; no legal routing of every net on the LUT does either.
pub fn permute(lut: &LutInputs, permutations: &[Permutation]) -> Result<LutInputs, PermuteError> {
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
                    .unwrap_or_else(|| to.port())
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
        from: LutPin,
        first: String,
        second: String,
    },
    #[error("LUT {cell} input {pin} holds net {held}, but the permutation pip through {pin} routes net {routed}. Route every net on the LUT's inputs together.")]
    InputOnAnotherNet {
        cell: String,
        pin: LutPin,
        held: String,
        routed: String,
    },
    #[error("Cell {cell} sinks the LUT permutation pip {pip} on port {port}, not on {expected}. Only LUT inputs may end a permutation pip.")]
    NotLutInput {
        cell: String,
        pip: String,
        port: String,
        expected: LutPin,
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
    NoIdentityPip { pip: String, from: LutPin },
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

/// Apply [`permute`] to every LUT reached through a LUT permutation pip, and replace each
/// non-identity perm pip by the identity pip of its tile input. A second call changes nothing.
/// Panics on a chipdb of another uarch, whose pip flags mean something else.
pub fn fixup_lut_permutations(
    ctx: &mut Context,
) -> Result<LutPermutationFixup, LutPermutationError> {
    assert_eq!(
        ctx.chipdb().uarch(),
        XILINX_UARCH,
        "LUT permutation pips exist only in the Himbächel xilinx uarch"
    );
    let eighths = routed_permutations(ctx);
    let sinks = lut_input_sinks(ctx, &eighths);
    let mut fixup = LutPermutationFixup::default();
    for routed in eighths.values() {
        let luts = eighth_luts(ctx, &sinks, routed)?;
        let permutations: Vec<Permutation> = routed.iter().map(|r| r.permutation).collect();
        let plans = luts
            .into_iter()
            .map(|cell| {
                let current = lut_inputs(ctx, cell)?;
                let permuted = permute(&current, &permutations)
                    .map_err(|error| permute_error(ctx, cell, error))?;
                Ok((cell, current, permuted))
            })
            .collect::<Result<Vec<_>, LutPermutationError>>()?;
        fixup.replaced_pips += replace_with_identity_pips(ctx, routed)?;
        fixup.luts += plans.len();
        rewire(ctx, &plans);
    }
    Ok(fixup)
}

fn permute_error(ctx: &Context, cell: CellId, error: PermuteError) -> LutPermutationError {
    let cell = ctx.name_of(ctx.design.cell(cell).name).to_owned();
    let net = |net: NetId| ctx.name_of(ctx.design.net(net).name).to_owned();
    match error {
        PermuteError::SplitTileInput {
            from,
            first,
            second,
        } => LutPermutationError::SplitTileInput {
            cell,
            from,
            first: net(first),
            second: net(second),
        },
        PermuteError::InputOnAnotherNet { pin, held, routed } => {
            LutPermutationError::InputOnAnotherNet {
                cell,
                pin,
                held: net(held),
                routed: net(routed),
            }
        }
    }
}

fn routed_permutations(ctx: &Context) -> BTreeMap<(i32, u8), Vec<RoutedPermutation>> {
    let chipdb = ctx.chipdb();
    let mut eighths: BTreeMap<(i32, u8), Vec<RoutedPermutation>> = BTreeMap::new();
    for (net, info) in ctx.design.iter_alive_nets() {
        for binding in info.wires.values() {
            let Some(pip) = binding.pip else {
                continue;
            };
            let Some(decoded) = lut_permutation_pip(chipdb, pip) else {
                continue;
            };
            eighths
                .entry((pip.tile(), decoded.eighth))
                .or_default()
                .push(RoutedPermutation {
                    pip,
                    permutation: Permutation {
                        from: LutPin::new(decoded.from),
                        to: LutPin::new(decoded.to),
                        net,
                    },
                    strength: binding.strength,
                });
        }
    }
    for routed in eighths.values_mut() {
        routed.sort_by_key(|r| r.permutation);
    }
    eighths
}

fn lut_input_sinks(
    ctx: &Context,
    eighths: &BTreeMap<(i32, u8), Vec<RoutedPermutation>>,
) -> FxHashMap<WireId, Vec<(CellId, IdString)>> {
    let nets: BTreeSet<NetId> = eighths
        .values()
        .flatten()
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

fn eighth_luts(
    ctx: &Context,
    sinks: &FxHashMap<WireId, Vec<(CellId, IdString)>>,
    routed: &[RoutedPermutation],
) -> Result<BTreeSet<CellId>, LutPermutationError> {
    let chipdb = ctx.chipdb();
    let mut luts = BTreeSet::new();
    for r in routed {
        let input = chipdb.canonical_wire(chipdb.pip_dst_wire(r.pip));
        for &(cell, port) in sinks.get(&input).into_iter().flatten() {
            let expected = r.permutation.to;
            if ctx.name_of(port) != expected.port() {
                return Err(LutPermutationError::NotLutInput {
                    cell: ctx.name_of(ctx.design.cell(cell).name).to_owned(),
                    pip: pip_name(ctx, r.pip),
                    port: ctx.name_of(port).to_owned(),
                    expected,
                });
            }
            luts.insert(cell);
        }
    }
    Ok(luts)
}

fn lut_inputs(ctx: &Context, cell: CellId) -> Result<LutInputs, LutPermutationError> {
    let info = ctx.design.cell(cell);
    let mut inputs = LutInputs::default();
    for pin in LutPin::ALL {
        inputs.nets[pin.index()] = info.port_net(ctx.id(pin.port().as_str()));
        inputs.orig_ports[pin.index()] =
            match info.attrs.get(&ctx.id(pin.orig_port_attr().as_str())) {
                None => None,
                Some(Property::String(orig_port)) => Some(orig_port.clone()),
                Some(_) => {
                    return Err(LutPermutationError::OrigPortNotString {
                        cell: ctx.name_of(info.name).to_owned(),
                        attr: pin.orig_port_attr(),
                    })
                }
            };
    }
    Ok(inputs)
}

fn replace_with_identity_pips(
    ctx: &mut Context,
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
                net: ctx
                    .name_of(ctx.design.net(r.permutation.net).name)
                    .to_owned(),
                wire: wire_name(ctx, input),
            });
        }
        ctx.unbind_pip(r.pip);
        ctx.unbind_wire(input);
        ctx.design.net_edit(r.permutation.net).remove_wire(input);
    }
    for r in &moved {
        let identity = identity_pip(ctx, r)?;
        let input = ctx.chipdb().pip_dst_wire(identity);
        if ctx.net(r.permutation.net).wires().contains_key(&input) {
            continue;
        }
        if let Some((owner, _)) = ctx.wire_binding(input) {
            return Err(LutPermutationError::WireTaken {
                net: ctx
                    .name_of(ctx.design.net(r.permutation.net).name)
                    .to_owned(),
                wire: wire_name(ctx, input),
                owner: ctx.name_of(ctx.design.net(owner).name).to_owned(),
            });
        }
        ctx.bind_pip(identity, r.permutation.net, r.strength);
        ctx.bind_wire(input, r.permutation.net, r.strength);
        ctx.design
            .net_edit(r.permutation.net)
            .add_wire(input, Some(identity), r.strength);
    }
    Ok(moved.len())
}

fn identity_pip(ctx: &Context, r: &RoutedPermutation) -> Result<PipId, LutPermutationError> {
    let chipdb = ctx.chipdb();
    let eighth = lut_permutation_pip(chipdb, r.pip)
        .expect("a routed permutation is a LUT permutation pip")
        .eighth;
    let from = r.permutation.from;
    let is_identity = |pip: &PipId| {
        pip.tile() == r.pip.tile()
            && lut_permutation_pip(chipdb, *pip).is_some_and(|decoded| {
                decoded.eighth == eighth && decoded.from == from.0 && decoded.to == from.0
            })
    };
    let siblings = chipdb
        .routing_graph()
        .downhill_of(chipdb.pip_src_wire(r.pip));
    let identity = siblings.map(|arc| arc.pip).filter(is_identity).last();
    identity.ok_or_else(|| LutPermutationError::NoIdentityPip {
        pip: pip_name(ctx, r.pip),
        from,
    })
}

fn rewire(ctx: &mut Context, plans: &[(CellId, LutInputs, LutInputs)]) {
    for (cell, current, permuted) in plans {
        for pin in LutPin::ALL {
            let i = pin.index();
            if current.nets[i] != permuted.nets[i] && current.nets[i].is_some() {
                let port = ctx.id(pin.port().as_str());
                disconnect_port(ctx, *cell, port);
            }
        }
    }
    for (cell, current, permuted) in plans {
        for pin in LutPin::ALL {
            let i = pin.index();
            let port = ctx.id(pin.port().as_str());
            if let (true, Some(net)) = (current.nets[i] != permuted.nets[i], permuted.nets[i]) {
                if ctx.design.cell(*cell).port_type(port).is_none() {
                    ctx.design.cell_edit(*cell).add_port(port, PortType::In);
                }
                connect_port(ctx, *cell, port, net);
            }
            if current.orig_ports[i] != permuted.orig_ports[i] {
                let attr = ctx.id(pin.orig_port_attr().as_str());
                let attrs = &mut ctx.design.cell_mut(*cell).attrs;
                match &permuted.orig_ports[i] {
                    Some(orig_port) => attrs.insert(attr, Property::String(orig_port.clone())),
                    None => attrs.remove(&attr),
                };
            }
        }
    }
}
