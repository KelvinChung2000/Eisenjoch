//! The dedicated connections of a chip database: BEL input pins that only the output pins of
//! nearby BELs can drive, and input pins that such outputs reach without the general routing.

use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use super::passes::CellTypePort;
use crate::chipdb::{BelId, WireId};
use crate::context::{BelPin, Context};

const PIN_DIR_INPUT: i32 = 0;
/// The general routing leads to more wires than any dedicated connection has.
const MOST_DEDICATED_WIRES: usize = 256;
/// The pips of a connection inside a site, such as the output and the input multiplexer.
const MOST_LOCAL_PIPS: usize = 3;

/// How close the ends of a connection are. Two sites on one wire, such as the variants of an IO
/// site, differ in the distance only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    pips: usize,
    distance: u32,
}

/// The BELs on both ends of the dedicated connections to one pin of a BEL type, the closest
/// ones first.
#[derive(Debug)]
pub(super) struct DedicatedPin {
    drivers: FxHashMap<BelId, Vec<BelPin>>,
    users: FxHashMap<BelPin, Vec<BelId>>,
    /// The general routing reaches the pin on other BELs of the type, or a driver reaches it in
    /// several tiles, as that of a clock does.
    pub(super) is_routed_elsewhere: bool,
}

impl DedicatedPin {
    /// The BEL of `driver.cell_type` whose pin drives the input of `user`.
    pub(super) fn driver(&self, ctx: &Context, user: BelId, driver: CellTypePort) -> Option<BelId> {
        let drivers = self.drivers.get(&user)?.iter();
        let mut fitting = drivers.filter(|pin| driver.fits(ctx, **pin));
        fitting.next().map(BelPin::bel)
    }

    /// The BEL whose input `driver` drives.
    pub(super) fn user(&self, driver: BelPin) -> Option<BelId> {
        self.users.get(&driver)?.first().copied()
    }

    pub(super) fn connects(&self, user: BelId, driver: BelPin) -> bool {
        let drivers = self.drivers.get(&user);
        drivers.is_some_and(|drivers| drivers.contains(&driver))
    }

    pub(super) fn has_driver(&self, ctx: &Context, driver: CellTypePort) -> bool {
        self.users.keys().any(|&pin| driver.fits(ctx, pin))
    }

    /// The names of the pins that drive the input on some BEL, sorted.
    pub(super) fn driver_names(&self, ctx: &Context) -> Vec<String> {
        let name = |pin: &BelPin| {
            format!(
                "{}.{}",
                ctx.bel(pin.bel()).bel_type(),
                ctx.name_of(pin.port())
            )
        };
        let mut names: Vec<_> = self.users.keys().map(name).collect();
        names.sort_unstable();
        names.dedup();
        names
    }
}

impl CellTypePort {
    fn fits(self, ctx: &Context, pin: BelPin) -> bool {
        self.port == pin.port() && ctx.id(ctx.bel(pin.bel()).bel_type()) == self.cell_type
    }
}

/// The connections to the pins that a design uses, each one searched on the first question.
#[derive(Default)]
pub(super) struct Connections {
    dedicated: FxHashMap<CellTypePort, Option<Arc<DedicatedPin>>>,
    local: FxHashMap<CellTypePort, Arc<FxHashMap<CellTypePort, Vec<i32>>>>,
    reaches_routing: FxHashMap<CellTypePort, bool>,
}

impl Connections {
    /// `None` for a pin that the general routing reaches on each BEL of the type.
    pub(super) fn dedicated(
        &mut self,
        ctx: &Context,
        user: CellTypePort,
    ) -> Option<Arc<DedicatedPin>> {
        let search = || find_dedicated(ctx, user).map(Arc::new);
        self.dedicated.entry(user).or_insert_with(search).clone()
    }

    /// How far the z of the input's BEL is above the BEL that `driver` is on, for each
    /// connection inside a tile.
    pub(super) fn local_steps(
        &mut self,
        ctx: &Context,
        user: CellTypePort,
        driver: CellTypePort,
    ) -> Vec<i32> {
        let search = || Arc::new(find_local(ctx, user));
        let drivers = self.local.entry(user).or_insert_with(search);
        drivers.get(&driver).cloned().unwrap_or_default()
    }

    /// Whether the output reaches the general routing from some BEL of the type.
    pub(super) fn reaches_routing(&mut self, ctx: &Context, driver: CellTypePort) -> bool {
        let search = || {
            let bels = ctx.bels_valid_for_cell_type(driver.cell_type);
            let mut kinds = FxHashSet::default();
            let kind = |bel: BelId| (ctx.chipdb().tile_type_index(bel.tile()), bel.index());
            let wires = (bels.iter())
                .filter(|&&bel| kinds.insert(kind(bel)))
                .filter_map(|&bel| ctx.bel_pin_wire(BelPin::new(bel, driver.port)));
            wires
                .into_iter()
                .any(|wire| leads_to_general_routing(ctx, wire.id()))
        };
        *self.reaches_routing.entry(driver).or_insert_with(search)
    }
}

/// BELs of one type can stand in different sites, so each kind of BEL answers for itself.
fn find_dedicated(ctx: &Context, user: CellTypePort) -> Option<DedicatedPin> {
    let chipdb = ctx.chipdb();
    let kind = |bel: BelId| (chipdb.tile_type_index(bel.tile()), bel.index());
    let mut routed = FxHashSet::default();
    let mut drivers: FxHashMap<BelId, Vec<(Rank, BelPin)>> = FxHashMap::default();
    for &bel in ctx.bels_valid_for_cell_type(user.cell_type).iter() {
        let wire = ctx.bel_pin_wire(BelPin::new(bel, user.port));
        let Some(wire) = wire.filter(|_| !routed.contains(&kind(bel))) else {
            continue;
        };
        match dedicated_drivers(ctx, bel, wire.id()) {
            Some(found) => drop(drivers.insert(bel, found)),
            None => drop(routed.insert(kind(bel))),
        }
    }
    drivers.retain(|&bel, _| !routed.contains(&kind(bel)));
    let mut ranked: FxHashMap<BelPin, Vec<(Rank, BelId)>> = FxHashMap::default();
    for (&bel, drivers) in &drivers {
        for &(rank, driver) in drivers {
            ranked.entry(driver).or_default().push((rank, bel));
        }
    }
    let reaches_one_tile = |bels: &Vec<(Rank, BelId)>| {
        let mut tiles = bels.iter().map(|(_, bel)| bel.tile());
        let first = tiles.next();
        tiles.all(|tile| Some(tile) == first)
    };
    let sources = ranked.len();
    ranked.retain(|_, bels| reaches_one_tile(bels));
    let has_broadcast = ranked.len() < sources;
    for drivers in drivers.values_mut() {
        drivers.retain(|(_, driver)| ranked.contains_key(driver));
    }
    drivers.retain(|_, drivers| !drivers.is_empty());
    let users = ranked.into_iter().map(|(driver, mut bels)| {
        bels.sort_unstable();
        (driver, bels.into_iter().map(|(_, bel)| bel).collect())
    });
    let drivers = drivers.into_iter().map(|(bel, drivers)| {
        let drivers = drivers.into_iter().map(|(_, driver)| driver);
        (bel, drivers.collect())
    });
    let found = DedicatedPin {
        drivers: drivers.collect(),
        users: users.collect(),
        is_routed_elsewhere: has_broadcast || !routed.is_empty(),
    };
    (!found.drivers.is_empty()).then_some(found)
}

/// The output pins that reach `wire` apart from those of `user`, the closest first. `None` if
/// the general routing reaches it too.
fn dedicated_drivers(ctx: &Context, user: BelId, wire: WireId) -> Option<Vec<(Rank, BelPin)>> {
    let chipdb = ctx.chipdb();
    let slot = chipdb.bel_loc(user).z;
    let mut wires = vec![(0, chipdb.canonical_wire(wire))];
    let mut drivers = Vec::new();
    let mut next = 0;
    while let Some(&(pips, wire)) = wires.get(next) {
        next += 1;
        chipdb.node_members_cb(wire, |member| {
            let pins = output_pins(ctx, member).filter(|pin| pin.bel() != user);
            drivers.extend(pins.map(|pin| {
                let distance = slot.abs_diff(chipdb.bel_loc(pin.bel()).z);
                (Rank { pips, distance }, pin)
            }));
        });
        chipdb.pips_uphill_cb(wire, |pip| {
            let source = chipdb.canonical_wire(chipdb.pip_src_wire(pip));
            if wires.iter().all(|&(_, wire)| wire != source) {
                wires.push((pips + 1, source));
            }
        });
        if wires.len() > MOST_DEDICATED_WIRES {
            return None;
        }
    }
    drivers.sort_by_key(|&(rank, _)| rank);
    Some(drivers)
}

fn output_pins(ctx: &Context, wire: WireId) -> impl Iterator<Item = BelPin> + '_ {
    let chipdb = ctx.chipdb();
    let pins = chipdb.wire_info(wire).bel_pins.get().iter();
    pins.filter_map(move |pin| {
        let bel = BelId::new(wire.tile(), pin.bel);
        let mut pins = chipdb.bel_info(bel).pins.get().iter();
        let is_input = pins
            .find(|other| other.name() == pin.pin)
            .is_none_or(|pin| pin.dir() == PIN_DIR_INPUT);
        let name = chipdb.constid_str(pin.pin)?;
        (!is_input).then(|| BelPin::new(bel, ctx.id(name)))
    })
}

/// The outputs that reach the pin by a few pips of its own tile and by no wire of the general
/// routing. One tile of each type answers for all of them.
fn find_local(ctx: &Context, user: CellTypePort) -> FxHashMap<CellTypePort, Vec<i32>> {
    let chipdb = ctx.chipdb();
    let mut steps: FxHashMap<CellTypePort, Vec<i32>> = FxHashMap::default();
    let mut seen = FxHashSet::default();
    for &bel in ctx.bels_valid_for_cell_type(user.cell_type).iter() {
        if !seen.insert((chipdb.tile_type_index(bel.tile()), bel.index())) {
            continue;
        }
        let Some(wire) = ctx.bel_pin_wire(BelPin::new(bel, user.port)) else {
            continue;
        };
        let mut wires = vec![wire.id()];
        for _ in 0..MOST_LOCAL_PIPS {
            let mut sources = Vec::new();
            for &wire in &wires {
                chipdb.pips_uphill_cb(wire, |pip| {
                    let source = chipdb.pip_src_wire(pip);
                    if source.tile() == bel.tile()
                        && chipdb.canonical_wire(source).tile() == bel.tile()
                    {
                        sources.push(source);
                    }
                });
            }
            for &source in &sources {
                for driver in output_pins(ctx, source).filter(|pin| pin.bel() != bel) {
                    let step = chipdb.bel_loc(bel).z - chipdb.bel_loc(driver.bel()).z;
                    let driver =
                        CellTypePort::new(ctx.id(ctx.bel(driver.bel()).bel_type()), driver.port());
                    let known = steps.entry(driver).or_default();
                    if !known.contains(&step) {
                        known.push(step);
                    }
                }
            }
            sources.retain(|&wire| !leads_to_general_routing(ctx, wire));
            wires = sources;
        }
    }
    steps
}

fn leads_to_general_routing(ctx: &Context, wire: WireId) -> bool {
    let chipdb = ctx.chipdb();
    let start = chipdb.canonical_wire(wire);
    let mut seen = FxHashSet::from_iter([start]);
    let mut open = vec![start];
    while let Some(wire) = open.pop() {
        chipdb.pips_downhill_cb(wire, |pip| {
            let sink = chipdb.canonical_wire(chipdb.pip_dst_wire(pip));
            if seen.insert(sink) {
                open.push(sink);
            }
        });
        if seen.len() > MOST_DEDICATED_WIRES {
            return true;
        }
    }
    false
}
