use std::fmt;
use std::hash::Hash;

use rustc_hash::{FxHashMap, FxHashSet};
use thiserror::Error;

use super::{Command, Located, NamePattern, PlugArc, PlugPort};
use crate::chipdb::{BelId, Loc, PackageError, PipId, WireId};
use crate::common::{DelayPair, DelayT, IdString};
use crate::context::Context;
use crate::flow::clock_period_ps;
use crate::frontend::IO_CELL_PREFIX;
use crate::netlist::{self, CellId, PortType, Property, RegionPlug};
use crate::output::routed_json::{bel_name, pip_name, wire_name};
use crate::packer::{pad_peer, PackerError};

#[derive(Debug, Error)]
pub enum ApplyError {
    #[error(
        "PCF constraints place a port by the name of a pad BEL, and chip database {0} has no pads \
         that a name alone places. Constrain the pads in the netlist"
    )]
    NoNamedPads(String),
    #[error(transparent)]
    Package(#[from] PackageError),
    #[error("PCF line {line}: {fault}")]
    Command { line: usize, fault: ApplyFault },
}

#[derive(Debug, Error)]
pub enum ApplyFault {
    #[error("the design has no top-level port '{0}'")]
    UnknownPort(String),
    #[error("the design has no cell '{0}'")]
    UnknownCell(String),
    #[error("the design has no net '{0}'")]
    UnknownNet(String),
    #[error("the chipdb has no BEL '{0}'")]
    UnknownBel(String),
    #[error(transparent)]
    Port(#[from] PackerError),
    #[error("BEL {bel} has type {bel_type}, but IO cell {cell} has type {cell_type}")]
    BelType {
        bel: String,
        bel_type: String,
        cell: String,
        cell_type: String,
    },
    #[error("the chipdb has no wire '{0}'")]
    UnknownWire(String),
    #[error("cell {cell} has no port '{port}'")]
    UnknownCellPort { cell: String, port: String },
    #[error("cell {cell} is already constrained to {to}")]
    AlreadyConstrained { cell: String, to: String },
    #[error("{kind} {name} is already taken by cell {holder} on line {line}")]
    Taken {
        kind: Element,
        name: String,
        holder: String,
        line: usize,
    },
    #[error("{kind} {name} is prohibited")]
    Prohibited { kind: Element, name: String },
    #[error("region plug {cell} maps port {port} twice")]
    PlugPortTwice { cell: String, port: String },
    #[error("region plug {cell} leaves ports {ports:?} unmapped, but a plug maps every port")]
    PlugUnmapped { cell: String, ports: Vec<String> },
    #[error("region plug {cell} maps no port, so it has no location")]
    PlugWithoutPorts { cell: String },
    #[error("timing arc {from}:{to} on {cell} must run from an input port to an output port")]
    ArcDirection {
        cell: String,
        from: String,
        to: String,
    },
    #[error("no {kind} matches '{pattern}'")]
    NoMatch { kind: Element, pattern: String },
}

/// The chipdb element a `prohibit_*` command names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Element {
    Bel,
    Wire,
    Pip,
}

impl fmt::Display for Element {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Bel => "BEL",
            Self::Wire => "wire",
            Self::Pip => "pip",
        })
    }
}

/// What one command changed, for the log.
#[derive(Debug, Clone, PartialEq)]
pub enum Applied {
    Bel {
        cell: String,
        bel: String,
    },
    Frequency {
        net: String,
        mhz: f64,
    },
    Plug {
        cell: String,
        ports: usize,
        arcs: usize,
    },
    Prohibited {
        kind: Element,
        pattern: String,
        count: usize,
    },
}

impl fmt::Display for Applied {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bel { cell, bel } => write!(f, "Constrained {cell} to BEL {bel}"),
            Self::Frequency { net, mhz } => write!(f, "Constrained {net} to {mhz} MHz"),
            Self::Plug { cell, ports, arcs } => write!(
                f,
                "Made {cell} a region plug with {ports} port wires and {arcs} timing arcs"
            ),
            Self::Prohibited {
                kind,
                pattern,
                count,
            } => write!(f, "Prohibited {count} {kind}s matching '{pattern}'"),
        }
    }
}

/// Apply parsed PCF commands to an unpacked design, before packing.
///
/// `set_io` and `set_cell` write the `BEL` attribute the packer binds from. Fails on the
/// first command naming something the design or chipdb lacks, or a BEL or wire taken twice.
pub fn apply(ctx: &mut Context, commands: &[Located]) -> Result<Vec<Applied>, ApplyError> {
    if !ctx.pads_have_a_name_only()? {
        return Err(ApplyError::NoNamedPads(ctx.chipdb().name().to_owned()));
    }
    ctx.ensure_bel_buckets();
    let mut claims = Claims {
        bels: Taken::new(Element::Bel),
        wires: Taken::new(Element::Wire),
    };
    commands
        .iter()
        .map(|located| {
            apply_one(ctx, located, &mut claims).map_err(|fault| ApplyError::Command {
                line: located.line,
                fault,
            })
        })
        .collect()
}

#[derive(Debug, Clone)]
struct Claim {
    holder: String,
    line: usize,
}

/// The BELs or plug wires that earlier lines took. A later line may neither take nor prohibit them.
#[derive(Debug)]
struct Taken<T> {
    kind: Element,
    claims: FxHashMap<T, Claim>,
}

impl<T: Copy + Eq + Hash> Taken<T> {
    fn new(kind: Element) -> Self {
        Self {
            kind,
            claims: FxHashMap::default(),
        }
    }

    fn fault(&self, claim: &Claim, name: String) -> ApplyFault {
        ApplyFault::Taken {
            kind: self.kind,
            name,
            holder: claim.holder.clone(),
            line: claim.line,
        }
    }

    fn take(
        &mut self,
        element: T,
        name: &str,
        prohibited: bool,
        claim: Claim,
    ) -> Result<(), ApplyFault> {
        if prohibited {
            return Err(ApplyFault::Prohibited {
                kind: self.kind,
                name: name.to_owned(),
            });
        }
        if let Some(earlier) = self.claims.get(&element) {
            return Err(self.fault(earlier, name.to_owned()));
        }
        self.claims.insert(element, claim);
        Ok(())
    }

    fn expect_free(&self, elements: &[T], name_of: impl Fn(T) -> String) -> Result<(), ApplyFault> {
        for &element in elements {
            if let Some(claim) = self.claims.get(&element) {
                return Err(self.fault(claim, name_of(element)));
            }
        }
        Ok(())
    }
}

struct Claims {
    bels: Taken<BelId>,
    wires: Taken<WireId>,
}

fn apply_one(
    ctx: &mut Context,
    located: &Located,
    claims: &mut Claims,
) -> Result<Applied, ApplyFault> {
    match &located.command {
        Command::SetIo { port, pin } => {
            let buffer = ctx
                .design
                .cell_by_name(ctx.id(format!("{IO_CELL_PREFIX}{port}").as_str()))
                .ok_or_else(|| ApplyFault::UnknownPort(port.clone()))?;
            let io_cell = pad_peer(ctx, buffer)?;
            let bel = find_bel(ctx, pin)?;
            let bel_type = ctx.chipdb().bel_type(bel);
            let cell_type = ctx.name_of(ctx.design.cell(io_cell).cell_type);
            if bel_type != cell_type {
                return Err(ApplyFault::BelType {
                    bel: pin.clone(),
                    bel_type: bel_type.to_owned(),
                    cell: ctx.cell(io_cell).name().to_owned(),
                    cell_type: cell_type.to_owned(),
                });
            }
            constrain(ctx, io_cell, bel, pin, located.line, claims)
        }
        Command::SetCell { cell, bel: name } => {
            let cell_id = find_cell(ctx, cell)?;
            let bel = find_bel(ctx, name)?;
            constrain(ctx, cell_id, bel, name, located.line, claims)
        }
        Command::SetFrequency { net, mhz } => {
            let net_id = ctx
                .design
                .net_by_name(ctx.id(net.as_str()))
                .ok_or_else(|| ApplyFault::UnknownNet(net.clone()))?;
            ctx.design
                .net_edit(net_id)
                .set_clock_constraint(clock_period_ps(*mhz));
            Ok(Applied::Frequency {
                net: net.clone(),
                mhz: *mhz,
            })
        }
        Command::ProhibitBel(pattern) => {
            let bels = matching(Element::Bel, pattern, matching_bels(ctx, pattern))?;
            claims.bels.expect_free(&bels, |bel| bel_name(ctx, bel))?;
            for &bel in &bels {
                ctx.prohibit_bel(bel);
            }
            Ok(prohibited(Element::Bel, pattern, bels.len()))
        }
        Command::ProhibitWire(pattern) => {
            let nodes = matching(Element::Wire, pattern, matching_nodes(ctx, pattern))?;
            claims
                .wires
                .expect_free(&nodes, |node| wire_name(ctx, node))?;
            for &node in &nodes {
                ctx.prohibit_wire(node);
            }
            Ok(prohibited(Element::Wire, pattern, nodes.len()))
        }
        Command::ProhibitPip(pattern) => {
            let pips = matching(Element::Pip, pattern, matching_pips(ctx, pattern))?;
            for &pip in &pips {
                ctx.prohibit_pip(pip);
            }
            Ok(prohibited(Element::Pip, pattern, pips.len()))
        }
        Command::SetPseudoPlug { plug, ports, arcs } => {
            set_pseudo_plug(ctx, plug, ports, arcs, located.line, claims)
        }
    }
}

fn find_cell(ctx: &Context, name: &str) -> Result<CellId, ApplyFault> {
    ctx.design
        .cell_by_name(ctx.id(name))
        .ok_or_else(|| ApplyFault::UnknownCell(name.to_owned()))
}

/// Fails when an earlier line, a `BEL` attribute or a bound BEL already places `cell`.
fn unconstrained(ctx: &Context, cell: CellId) -> Result<(), ApplyFault> {
    let info = ctx.design.cell(cell);
    let existing = info
        .attrs
        .get(&ctx.id("BEL"))
        .map(|attr| format!("BEL {}", attr.as_str()))
        .or_else(|| {
            info.bel
                .map(|bound| format!("BEL {}", bel_name(ctx, bound)))
        })
        .or_else(|| info.plug().map(|_| "a region plug".to_owned()));
    match existing {
        Some(to) => Err(ApplyFault::AlreadyConstrained {
            cell: ctx.name_of(info.name).to_owned(),
            to,
        }),
        None => Ok(()),
    }
}

fn find_bel(ctx: &Context, name: &str) -> Result<BelId, ApplyFault> {
    ctx.chipdb()
        .bels()
        .find(|&bel| bel_name(ctx, bel) == name)
        .ok_or_else(|| ApplyFault::UnknownBel(name.to_owned()))
}

fn constrain(
    ctx: &mut Context,
    cell: CellId,
    bel: BelId,
    bel_label: &str,
    line: usize,
    claims: &mut Claims,
) -> Result<Applied, ApplyFault> {
    unconstrained(ctx, cell)?;
    let cell_name = ctx.cell(cell).name().to_owned();
    let claim = Claim {
        holder: cell_name.clone(),
        line,
    };
    claims
        .bels
        .take(bel, bel_label, ctx.is_bel_prohibited(bel), claim)?;
    let bel_attr = ctx.id("BEL");
    let chipdb = ctx.chipdb();
    let attribute = format!("{}.{}", chipdb.tile_name(bel.tile()), chipdb.bel_name(bel));
    ctx.design
        .cell_edit(cell)
        .set_attr(bel_attr, Property::string(attribute));
    Ok(Applied::Bel {
        cell: cell_name,
        bel: bel_label.to_owned(),
    })
}

fn matching<T>(kind: Element, pattern: &NamePattern, found: Vec<T>) -> Result<Vec<T>, ApplyFault> {
    if found.is_empty() {
        return Err(ApplyFault::NoMatch {
            kind,
            pattern: pattern.source.clone(),
        });
    }
    Ok(found)
}

fn prohibited(kind: Element, pattern: &NamePattern, count: usize) -> Applied {
    Applied::Prohibited {
        kind,
        pattern: pattern.source.clone(),
        count,
    }
}

fn matching_bels(ctx: &Context, pattern: &NamePattern) -> Vec<BelId> {
    ctx.chipdb()
        .bels()
        .filter(|&bel| pattern.matches(&bel_name(ctx, bel)))
        .collect()
}

/// Each node with a tile wire named `<tile>/<wire>` that `pattern` matches, as its canonical wire.
fn matching_nodes(ctx: &Context, pattern: &NamePattern) -> Vec<WireId> {
    let chipdb = ctx.chipdb();
    let nodes: FxHashSet<WireId> = chipdb
        .tile_wires()
        .filter(|&wire| pattern.matches(&wire_name(ctx, wire)))
        .map(|wire| chipdb.canonical_wire(wire))
        .collect();
    nodes.into_iter().collect()
}

fn matching_pips(ctx: &Context, pattern: &NamePattern) -> Vec<PipId> {
    ctx.chipdb()
        .pips()
        .filter(|&pip| pattern.matches(&pip_name(ctx, pip)))
        .collect()
}

/// Make `name` a region plug: each port on its node, each arc a timed input-to-output delay.
fn set_pseudo_plug(
    ctx: &mut Context,
    name: &str,
    ports: &[PlugPort],
    arcs: &[PlugArc],
    line: usize,
    claims: &mut Claims,
) -> Result<Applied, ApplyFault> {
    let cell = find_cell(ctx, name)?;
    unconstrained(ctx, cell)?;
    let mut port_wires: FxHashMap<IdString, WireId> = FxHashMap::default();
    for mapping in ports {
        let (port, _) = cell_port(ctx, cell, &mapping.port)?;
        let Ok(wire) = ctx.chipdb().wire_by_name(&mapping.wire) else {
            return Err(ApplyFault::UnknownWire(mapping.wire.clone()));
        };
        let claim = Claim {
            holder: name.to_owned(),
            line,
        };
        claims
            .wires
            .take(wire, &mapping.wire, ctx.is_wire_prohibited(wire), claim)?;
        if port_wires.insert(port, wire).is_some() {
            return Err(ApplyFault::PlugPortTwice {
                cell: name.to_owned(),
                port: mapping.port.clone(),
            });
        }
    }
    let unmapped: Vec<String> = ctx
        .design
        .cell(cell)
        .ports()
        .keys()
        .filter(|port| !port_wires.contains_key(port))
        .map(|&port| ctx.name_of(port).to_owned())
        .collect();
    if !unmapped.is_empty() {
        return Err(ApplyFault::PlugUnmapped {
            cell: name.to_owned(),
            ports: unmapped,
        });
    }
    let loc = centroid(ctx, port_wires.values()).ok_or_else(|| ApplyFault::PlugWithoutPorts {
        cell: name.to_owned(),
    })?;
    let arcs = arcs
        .iter()
        .map(|arc| plug_arc(ctx, cell, name, arc))
        .collect::<Result<Vec<_>, _>>()?;
    let applied = Applied::Plug {
        cell: name.to_owned(),
        ports: port_wires.len(),
        arcs: arcs.len(),
    };
    ctx.design.cell_edit(cell).set_plug(RegionPlug {
        loc,
        port_wires,
        arcs,
    });
    Ok(applied)
}

fn cell_port(ctx: &Context, cell: CellId, port: &str) -> Result<(IdString, PortType), ApplyFault> {
    let id = ctx.id(port);
    ctx.design
        .cell(cell)
        .ports()
        .get(&id)
        .map(|data| (id, data.port_type()))
        .ok_or_else(|| ApplyFault::UnknownCellPort {
            cell: ctx.cell(cell).name().to_owned(),
            port: port.to_owned(),
        })
}

fn plug_arc(
    ctx: &Context,
    cell: CellId,
    name: &str,
    arc: &PlugArc,
) -> Result<netlist::PlugArc, ApplyFault> {
    let (from, from_dir) = cell_port(ctx, cell, &arc.from)?;
    let (to, to_dir) = cell_port(ctx, cell, &arc.to)?;
    if from_dir == PortType::Out || to_dir == PortType::In {
        return Err(ApplyFault::ArcDirection {
            cell: name.to_owned(),
            from: arc.from.clone(),
            to: arc.to.clone(),
        });
    }
    Ok(netlist::PlugArc {
        from,
        to,
        delay: DelayPair::new(ns_to_ps(arc.min_ns), ns_to_ps(arc.max_ns)),
    })
}

fn ns_to_ps(ns: f64) -> DelayT {
    (ns * 1000.0).round() as DelayT
}

/// The rounded mean tile of `wires`, at `z = 0`; `None` for no wire.
fn centroid<'a>(ctx: &Context, wires: impl ExactSizeIterator<Item = &'a WireId>) -> Option<Loc> {
    let count = i32::try_from(wires.len()).expect("plug port count fits in i32");
    if count == 0 {
        return None;
    }
    let (x, y) = wires
        .map(|wire| ctx.chipdb().tile_xy(wire.tile()))
        .fold((0, 0), |(sx, sy), (x, y)| (sx + x, sy + y));
    Some(Loc::new(
        (x + count / 2) / count,
        (y + count / 2) / count,
        0,
    ))
}
