//! Carry chains as relatively placed macros. Only the preceding LC's Co reaches an LC's Ci, through
//! wires that nothing else drives, so the router cannot join chain members placed apart. Each LC
//! slot's Co -> Ci successor comes from the chipdb routing graph, and every chain clusters at those
//! offsets from its head, so fabrics with another LC count or carry direction work unchanged.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::{FxHashMap, FxHashSet};

use super::{BelRequests, LC_TYPE};
use crate::chipdb::{BelId, WireId};
use crate::common::IdString;
use crate::context::{BelPin, Context};
use crate::netlist::{CellId, CellPin, NetId};
use crate::packer::helpers::{join_cluster, start_cluster, ClusterOffset};
use crate::packer::{CarryFault, PackerError};

const CARRY_IN: &str = "Ci";
const CARRY_OUT: &str = "Co";

/// A tile offset and an absolute LC slot: a step to the next LC, or a member's place from the head.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RelativeSlot {
    dx: i32,
    dy: i32,
    z: i32,
}

/// The chipdb's dedicated Co -> Ci wiring as one step per LC slot. A chain starts at `head_z`, the
/// lowest slot whose Ci no LC of its own tile drives.
struct CarryGeometry {
    head_z: i32,
    steps: BTreeMap<i32, RelativeSlot>,
}

impl CarryGeometry {
    /// Fails when one Co reaches several Ci, when two LCs of one slot step differently, or when no
    /// LC has a dedicated successor.
    fn derive(ctx: &Context) -> Result<Self, CarryFault> {
        let chipdb = ctx.chipdb();
        let [ci, co] = [CARRY_IN, CARRY_OUT].map(|name| ctx.id(name));
        let lcs: Vec<BelId> = chipdb
            .bels()
            .filter(|&bel| chipdb.bel_type(bel) == LC_TYPE)
            .collect();
        let ci_owner: FxHashMap<WireId, BelId> = lcs
            .iter()
            .filter_map(|&bel| Some((ctx.bel_pin_wire(BelPin::new(bel, ci))?.id(), bel)))
            .collect();
        let mut steps = BTreeMap::new();
        let mut first_bel = BTreeMap::new();
        for &bel in &lcs {
            let Some(co_wire) = ctx.bel_pin_wire(BelPin::new(bel, co)) else {
                continue;
            };
            let next = match dedicated_sinks(ctx, co_wire.id(), &ci_owner)[..] {
                [] => continue,
                [next] => next,
                ref sinks => {
                    return Err(CarryFault::AmbiguousSuccessor {
                        bel: ctx.bel_location(bel).to_string(),
                        count: sinks.len(),
                    })
                }
            };
            let (from, to) = (chipdb.bel_loc(bel), chipdb.bel_loc(next));
            let step = RelativeSlot {
                dx: to.x - from.x,
                dy: to.y - from.y,
                z: to.z,
            };
            match steps.entry(from.z) {
                Entry::Vacant(entry) => {
                    entry.insert(step);
                    first_bel.insert(from.z, bel);
                }
                Entry::Occupied(entry) if *entry.get() == step => {}
                Entry::Occupied(_) => {
                    return Err(CarryFault::IrregularStep {
                        first: ctx.bel_location(first_bel[&from.z]).to_string(),
                        second: ctx.bel_location(bel).to_string(),
                    })
                }
            }
        }
        let entered_in_tile: BTreeSet<i32> = steps
            .values()
            .filter(|step| step.dx == 0 && step.dy == 0)
            .map(|step| step.z)
            .collect();
        let head_z = steps
            .keys()
            .copied()
            .find(|z| !entered_in_tile.contains(z))
            .ok_or(CarryFault::NoCarryWiring)?;
        Ok(Self { head_z, steps })
    }

    /// Each member's place relative to a head on slot `head_z`. Fails when the chain runs onto a
    /// slot without a successor.
    fn member_slots(&self, len: usize) -> Result<Vec<RelativeSlot>, CarryFault> {
        let mut slot = RelativeSlot {
            dx: 0,
            dy: 0,
            z: self.head_z,
        };
        let mut slots = vec![slot];
        while slots.len() < len {
            let step = self
                .steps
                .get(&slot.z)
                .ok_or(CarryFault::TooLong { len, z: slot.z })?;
            slot = RelativeSlot {
                dx: slot.dx + step.dx,
                dy: slot.dy + step.dy,
                z: step.z,
            };
            slots.push(slot);
        }
        Ok(slots)
    }
}

/// The LC BELs whose Ci `source` reaches through wires that each have a single driver.
fn dedicated_sinks(
    ctx: &Context,
    source: WireId,
    ci_owner: &FxHashMap<WireId, BelId>,
) -> Vec<BelId> {
    let graph = ctx.chipdb().routing_graph();
    let mut sinks = Vec::new();
    let mut seen = FxHashSet::default();
    let mut frontier = vec![source];
    while let Some(wire) = frontier.pop() {
        for arc in graph.downhill_of(wire) {
            let dst = graph.wire(arc.node);
            if graph.uphill_of(dst).count() == 1 && seen.insert(dst) {
                match ci_owner.get(&dst) {
                    Some(&bel) => sinks.push(bel),
                    None => frontier.push(dst),
                }
            }
        }
    }
    sinks
}

/// Cluster every chain of two or more LCs, rooted at its head with each member at its dedicated
/// Co -> Ci offset. Fails on a chain the fabric's carry wiring cannot carry or one whose member
/// requests a BEL.
pub(super) fn cluster_carry_chains(
    ctx: &mut Context,
    requests: &BelRequests,
) -> Result<(), PackerError> {
    let chains: Vec<Vec<CellId>> = carry_chains(ctx)?
        .into_iter()
        .filter(|chain| chain.len() > 1)
        .collect();
    let Some(first) = chains.first() else {
        return Ok(());
    };
    let geometry = CarryGeometry::derive(ctx).map_err(|fault| chain_error(ctx, first[0], fault))?;
    for chain in chains {
        if let Some((&cell, request)) = chain.iter().find_map(|cell| requests.get_key_value(cell)) {
            let fault = CarryFault::Pinned(ctx.bel_location(request.bel).to_string());
            return Err(chain_error(ctx, cell, fault));
        }
        let slots = geometry
            .member_slots(chain.len())
            .map_err(|fault| chain_error(ctx, chain[0], fault))?;
        constrain_chain(ctx, &chain, &slots);
    }
    Ok(())
}

fn constrain_chain(ctx: &mut Context, chain: &[CellId], slots: &[RelativeSlot]) {
    let root = chain[0];
    start_cluster(ctx, root, slots[0].z, true);
    for (&cell, slot) in chain.iter().zip(slots).skip(1) {
        let offset = ClusterOffset {
            x: slot.dx,
            y: slot.dy,
            z: slot.z,
            abs_z: true,
        };
        join_cluster(ctx, root, cell, offset);
    }
}

/// Every LC that uses Ci or Co, grouped head first along Co -> Ci.
fn carry_chains(ctx: &Context) -> Result<Vec<Vec<CellId>>, PackerError> {
    let pins = CarryPins::new(ctx);
    let carries: Vec<CellId> = ctx
        .design
        .iter_alive_cells()
        .filter(|(_, cell)| {
            cell.cell_type == pins.lc_type
                && (cell.port_net(pins.ci).is_some() || cell.port_net(pins.co).is_some())
        })
        .map(|(id, _)| id)
        .collect();
    let mut next = FxHashMap::default();
    let mut heads = Vec::new();
    for &cell in &carries {
        let info = ctx.design.cell(cell);
        if let Some(net) = info.port_net(pins.co) {
            if let Some(successor) = pins
                .successor(ctx, net)
                .map_err(|f| chain_error(ctx, cell, f))?
            {
                next.insert(cell, successor);
            }
        }
        match info.port_net(pins.ci) {
            None => heads.push(cell),
            Some(net) => pins
                .check_carry_driver(ctx, net)
                .map_err(|fault| chain_error(ctx, cell, fault))?,
        }
    }
    let mut chained = FxHashSet::default();
    let chains: Vec<Vec<CellId>> = heads
        .into_iter()
        .map(|head| {
            let chain: Vec<CellId> =
                std::iter::successors(Some(head), |cell| next.get(cell).copied()).collect();
            chained.extend(chain.iter().copied());
            chain
        })
        .collect();
    match carries.iter().find(|cell| !chained.contains(cell)) {
        Some(&looped) => Err(chain_error(ctx, looped, CarryFault::Loop)),
        None => Ok(chains),
    }
}

struct CarryPins {
    lc_type: IdString,
    ci: IdString,
    co: IdString,
}

impl CarryPins {
    fn new(ctx: &Context) -> Self {
        Self {
            lc_type: ctx.id(LC_TYPE),
            ci: ctx.id(CARRY_IN),
            co: ctx.id(CARRY_OUT),
        }
    }

    fn is_lc_pin(&self, ctx: &Context, pin: CellPin, port: IdString) -> bool {
        pin.port == port && ctx.design.cell(pin.cell).cell_type == self.lc_type
    }

    /// The LC whose Ci the Co net `net` drives. Fails when the net reaches anything else.
    fn successor(&self, ctx: &Context, net: NetId) -> Result<Option<CellId>, CarryFault> {
        let users: Vec<CellPin> = ctx.net(net).connected_users().collect();
        match users[..] {
            [] => Ok(None),
            [user] if self.is_lc_pin(ctx, user, self.ci) => Ok(Some(user.cell)),
            _ => {
                let stray = users
                    .iter()
                    .copied()
                    .find(|&user| !self.is_lc_pin(ctx, user, self.ci))
                    .unwrap_or_else(|| users[1]);
                Err(CarryFault::CoLeavesChain(ctx.pin_name(stray)))
            }
        }
    }

    fn check_carry_driver(&self, ctx: &Context, net: NetId) -> Result<(), CarryFault> {
        match ctx.design.net(net).driver() {
            Some(driver) if self.is_lc_pin(ctx, driver, self.co) => Ok(()),
            Some(driver) => Err(CarryFault::CiNotFromCarry(ctx.pin_name(driver))),
            None => Err(CarryFault::CiNotFromCarry(format!(
                "nothing (net {})",
                ctx.net(net).name()
            ))),
        }
    }
}

fn chain_error(ctx: &Context, cell: CellId, fault: CarryFault) -> PackerError {
    PackerError::CarryChain {
        cell: ctx.cell(cell).name().to_owned(),
        fault,
    }
}
