//! Site routability read from the PIPs inside sites, after upstream `fpga_interchange/site_router.cc`.
//! A site is legal when every net on a bound BEL pin reaches its in-site pins over site wires,
//! no site wire carries two nets, and a net with users elsewhere reaches a site exit. A wire that
//! joins two sites without the general routing, as in a carry chain, carries a net between them only.
//! Logical LUT inputs are site entries, so the site router skips them and the LUT pair rule decides.

use std::sync::{Arc, Mutex};

use rustc_hash::{FxHashMap, FxHashSet};

use super::dedicated_wires::{meets_general_routing, Direction};
use super::device::{PipClass, SiteArc, SitePlace, SiteWire, SiteWires, Wire};
use super::luts::LutRole;
use super::Context;
use crate::chipdb::{BelId, PipId, WireId};
use crate::common::IdString;
use crate::netlist::{CellId, CellPin, NetId, PortType};

struct BelPin {
    name: IdString,
    wire: Wire,
}

struct SiteBel {
    place: SitePlace,
    pins: Box<[BelPin]>,
}

#[derive(Default)]
struct TileSites {
    bels: Box<[Option<SiteBel>]>,
    site_bels: FxHashMap<u16, Vec<i32>>,
    pip_rules: Box<[PipRule]>,
    /// The LUT BELs with a write address on each wire, or a read address beside one.
    memory_addresses: FxHashMap<Wire, Vec<i32>>,
    /// The entries and exits that the general routing does not reach.
    dedicated: FxHashSet<Wire>,
    routes: Mutex<RouteCache>,
    verdicts: Mutex<FxHashMap<SiteShape, bool>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PipRule {
    Always,
    InVariant(SitePlace),
    Permutes(Wire),
    /// The PIP passes a net through this LUT slot, so none of its BELs may hold a cell.
    RoutesThrough(u16),
    Never,
}

impl PipRule {
    fn new(class: PipClass, dst: Wire) -> Self {
        match class {
            PipClass::SiteInternal(place) if place.variant > 0 => Self::InVariant(place),
            PipClass::LutPermutation(permutation) if !permutation.is_identity() => {
                Self::Permutes(dst)
            }
            PipClass::LutThrough(slot) => Self::RoutesThrough(slot),
            PipClass::Blocked => Self::Never,
            _ => Self::Always,
        }
    }
}

impl TileSites {
    fn new(ctx: &Context, tt_idx: i32, dedicated: FxHashSet<Wire>) -> Option<Self> {
        let device = ctx.device();
        let tile = device.tile_type(tt_idx);
        let chip = ctx.chipdb().tile_type_by_index(tt_idx);
        let memory_addresses = memory_addresses(ctx, tt_idx);
        let mut pip_rules: Vec<PipRule> = (0..)
            .zip(chip.pips.get())
            .map(|(index, pip)| PipRule::new(tile.pip_class(index), pip.dst_wire))
            .collect();
        for rule in &mut pip_rules {
            if matches!(rule, PipRule::Permutes(wire) if !memory_addresses.contains_key(wire)) {
                *rule = PipRule::Always;
            }
        }
        if pip_rules.iter().all(|&rule| rule == PipRule::Always) {
            pip_rules.clear();
        }
        if tile.site_wires.is_empty() && pip_rules.is_empty() {
            return None;
        }
        let bels: Box<[Option<SiteBel>]> = (chip.bels.get().iter())
            .zip(&tile.bels)
            .map(|(data, bel)| {
                let place = bel.place?;
                let ports = bel.lut.as_ref().map(|lut| device.ports_of(lut));
                let pins = data
                    .pins
                    .get()
                    .iter()
                    .filter(|pin| tile.site_wires.get(pin.wire()).is_some())
                    .map(|pin| BelPin {
                        name: IdString(pin.name()),
                        wire: pin.wire(),
                    })
                    .filter(|pin| {
                        ports.is_none_or(|ports| ports.role(pin.name) != LutRole::LogicalInput)
                    })
                    .collect::<Box<[BelPin]>>();
                (!pins.is_empty()).then_some(SiteBel { place, pins })
            })
            .collect();
        let mut site_bels: FxHashMap<u16, Vec<i32>> = FxHashMap::default();
        for (index, bel) in bels.iter().enumerate() {
            if let Some(bel) = bel {
                site_bels
                    .entry(bel.place.site)
                    .or_default()
                    .push(index as i32);
            }
        }
        Some(Self {
            bels,
            site_bels,
            pip_rules: pip_rules.into_boxed_slice(),
            memory_addresses,
            dedicated,
            routes: Mutex::default(),
            verdicts: Mutex::default(),
        })
    }

    fn bound_bels<'a>(
        &'a self,
        ctx: &'a Context,
        tile: i32,
        site: u16,
    ) -> impl Iterator<Item = (&'a SiteBel, CellId)> + 'a {
        self.site_bels
            .get(&site)
            .into_iter()
            .flatten()
            .filter_map(move |&index| {
                let cell = ctx.conflicting_bel_cell(BelId::new(tile, index))?;
                Some((
                    self.bels[index as usize]
                        .as_ref()
                        .expect("site_bels lists only site BELs"),
                    cell,
                ))
            })
    }
}

fn memory_addresses(ctx: &Context, tt_idx: i32) -> FxHashMap<Wire, Vec<i32>> {
    let device = ctx.device();
    let mut addresses: FxHashMap<Wire, Vec<i32>> = FxHashMap::default();
    let chip = ctx.chipdb().tile_type_by_index(tt_idx).bels.get();
    for ((index, data), bel) in (0..).zip(chip).zip(&device.tile_type(tt_idx).bels) {
        let Some(lut) = bel.lut.as_ref().filter(|lut| lut.takes_memory) else {
            continue;
        };
        let ports = device.ports_of(lut);
        for pin in data.pins.get() {
            let role = ports.role(IdString(pin.name()));
            if matches!(role, LutRole::LogicalInput | LutRole::WritePort) {
                addresses.entry(pin.wire()).or_default().push(index);
            }
        }
    }
    addresses
}

/// The variant a site is configured in: that of its bound BELs of nonzero variant, or `0`
/// when it has none. `None` when bound BELs disagree on a nonzero variant.
fn site_variant(bound: impl IntoIterator<Item = u8>) -> Option<u8> {
    let mut variants = bound.into_iter().filter(|&variant| variant != 0);
    let variant = variants.next().unwrap_or(0);
    variants.all(|other| other == variant).then_some(variant)
}

struct Route {
    wires: Vec<Wire>,
    via_entry: bool,
}

/// What joins a net to its pins outside the site.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
enum Reach {
    Routing,
    /// Dedicated wires, or the general routing.
    Any,
}

enum DemandKind {
    Sink,
    Exit { forced: bool },
}

struct Demand {
    net: usize,
    kind: DemandKind,
    routes: Arc<[Route]>,
}

/// The site routes of one demand, which depend only on the tile type and these fields.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum RouteKey {
    Sink {
        variant: u8,
        sink: Wire,
        driver: Option<Wire>,
        entry: Reach,
    },
    Exit {
        variant: u8,
        driver: Wire,
        exit: Reach,
    },
    Driver(Wire),
}

type RouteCache = FxHashMap<RouteKey, Arc<[Route]>>;

struct SiteProblem<'a> {
    wires: &'a SiteWires,
    /// The entries and exits that the general routing does not reach.
    dedicated: &'a FxHashSet<Wire>,
    variant: u8,
}

impl SiteProblem<'_> {
    fn usable(&self, pip: &SiteArc) -> bool {
        pip.variant == 0 || pip.variant == self.variant
    }

    fn joins(&self, wire: Wire, reach: Reach) -> bool {
        reach == Reach::Any || !self.dedicated.contains(&wire)
    }

    fn sink_routes(&self, sink: Wire, driver: Option<Wire>, entry: Reach) -> Vec<Route> {
        self.routes_from(
            sink,
            |site_wire| &site_wire.uphill,
            |wire, site_wire| {
                let at_driver = Some(wire) == driver;
                (at_driver || site_wire.entry && self.joins(wire, entry)).then_some(!at_driver)
            },
        )
    }

    fn exit_routes(&self, driver: Wire, exit: Reach) -> Vec<Route> {
        self.routes_from(
            driver,
            |site_wire| &site_wire.downhill,
            |wire, site_wire| (site_wire.exit && self.joins(wire, exit)).then_some(false),
        )
    }

    /// Every simple path from `start` over the pips `next` lists to the first wire where `end`
    /// gives the route's `via_entry`.
    fn routes_from(
        &self,
        start: Wire,
        next: impl Fn(&SiteWire) -> &[SiteArc],
        end: impl Fn(Wire, &SiteWire) -> Option<bool>,
    ) -> Vec<Route> {
        let mut routes = Vec::new();
        self.search(&mut vec![start], &next, &end, &mut routes);
        routes
    }

    fn search(
        &self,
        path: &mut Vec<Wire>,
        next: &impl Fn(&SiteWire) -> &[SiteArc],
        end: &impl Fn(Wire, &SiteWire) -> Option<bool>,
        routes: &mut Vec<Route>,
    ) {
        let wire = *path.last().expect("a route search path holds its start");
        let site_wire = self.wires.get(wire).expect("a route is on site wires");
        if let Some(via_entry) = end(wire, site_wire) {
            routes.push(Route {
                wires: path.clone(),
                via_entry,
            });
            return;
        }
        for pip in next(site_wire).iter().filter(|pip| self.usable(pip)) {
            if !path.contains(&pip.wire) {
                path.push(pip.wire);
                self.search(path, next, end, routes);
                path.pop();
            }
        }
    }
}

/// One net's pins on site wires of one site.
#[derive(Default)]
struct SiteNet {
    driver: Option<Wire>,
    /// Each one with what joins it to a driver outside the site.
    sinks: Vec<(Wire, Reach)>,
    /// What joins its driver to its users outside the site. `None` without such users.
    exit: Option<Reach>,
}

/// Everything [`route_site`] reads from one site's nets: its search is exhaustive,
/// so the verdict does not depend on net order or net identity.
#[derive(PartialEq, Eq, Hash)]
struct SiteShape {
    variant: u8,
    nets: Vec<NetShape>,
}

/// The driver, the sinks and the exit of one net.
type NetShape = (Option<Wire>, Vec<(Wire, Reach)>, Option<Reach>);

impl SiteShape {
    fn new(variant: u8, nets: &[SiteNet]) -> Self {
        let mut nets: Vec<_> = nets
            .iter()
            .map(|net| {
                let mut sinks = net.sinks.clone();
                sinks.sort_unstable();
                (net.driver, sinks, net.exit)
            })
            .collect();
        nets.sort_unstable();
        Self { variant, nets }
    }
}

struct Search<'a> {
    demands: &'a [Demand],
    occupancy: FxHashMap<Wire, (usize, u32)>,
    entry_routes: FxHashMap<usize, u32>,
}

impl Search<'_> {
    fn claim(&mut self, net: usize, route: &Route) -> bool {
        let free = route.wires.iter().all(|wire| {
            self.occupancy
                .get(wire)
                .is_none_or(|&(owner, _)| owner == net)
        });
        if free {
            for &wire in &route.wires {
                self.occupancy.entry(wire).or_insert((net, 0)).1 += 1;
            }
            if route.via_entry {
                *self.entry_routes.entry(net).or_default() += 1;
            }
        }
        free
    }

    fn release(&mut self, net: usize, route: &Route) {
        for wire in &route.wires {
            let count = &mut self
                .occupancy
                .get_mut(wire)
                .expect("released wire was claimed")
                .1;
            *count -= 1;
            if *count == 0 {
                self.occupancy.remove(wire);
            }
        }
        if route.via_entry {
            *self
                .entry_routes
                .get_mut(&net)
                .expect("released entry route was claimed") -= 1;
        }
    }

    fn solve(&mut self, next: usize) -> bool {
        let Some(demand) = self.demands.get(next) else {
            return true;
        };
        if let DemandKind::Exit { forced } = demand.kind {
            let required = forced || self.entry_routes.get(&demand.net).is_some_and(|&n| n > 0);
            if !required {
                return self.solve(next + 1);
            }
        }
        for route in demand.routes.iter() {
            if self.claim(demand.net, route) {
                if self.solve(next + 1) {
                    return true;
                }
                self.release(demand.net, route);
            }
        }
        false
    }
}

/// The rules of the sites that the device section declares: site routability for
/// `isBelLocationValid` and the PIP availability for `checkPipAvail`.
pub struct SiteRouter {
    tile_types: Box<[Option<TileSites>]>,
    dedicated: DedicatedPins,
}

/// The BEL pins that dedicated wires join to other sites.
#[derive(Default)]
struct DedicatedPins {
    /// The inputs that the general routing reaches on no BEL of the type.
    inputs: FxHashSet<TypePin>,
    outputs: FxHashSet<TypePin>,
}

/// A pin of a BEL type.
type TypePin = (IdString, IdString);

impl DedicatedPins {
    fn new(ctx: &Context, tile_types: &[Option<TileSites>]) -> Self {
        let mut pins = Self::default();
        let mut routed = FxHashSet::default();
        for (index, sites) in (0..).zip(tile_types) {
            let Some(sites) = sites else { continue };
            let wires = &ctx.device().tile_type(index).site_wires;
            let chip = ctx.chipdb().tile_type_by_index(index);
            let is_dedicated = |wire: &Wire| sites.dedicated.contains(wire);
            for bel in chip.bels.get() {
                for pin in bel.pins.get() {
                    if wires.get(pin.wire()).is_none() {
                        continue;
                    }
                    let of_type = (IdString(bel.bel_type()), IdString(pin.name()));
                    if pin.dir() == PortType::In as i32 {
                        let mut entries = wires.entries_to(pin.wire()).peekable();
                        if entries.peek().is_none() {
                            continue;
                        }
                        let all_dedicated = entries.all(|wire| is_dedicated(&wire));
                        let kind = if all_dedicated {
                            &mut pins.inputs
                        } else {
                            &mut routed
                        };
                        kind.insert(of_type);
                    } else if wires.exits_of(pin.wire()).any(|wire| is_dedicated(&wire)) {
                        pins.outputs.insert(of_type);
                    }
                }
            }
        }
        pins.inputs.retain(|pin| !routed.contains(pin));
        pins
    }

    fn of_cell(ctx: &Context, pin: CellPin) -> TypePin {
        (
            ctx.resolve_bucket(ctx.design.cell(pin.cell).cell_type),
            pin.port,
        )
    }

    /// What joins the input `pin` to `driver` in another site.
    fn entry(&self, ctx: &Context, driver: CellPin, pin: CellPin) -> Reach {
        let is_dedicated = self.inputs.contains(&Self::of_cell(ctx, pin))
            && self.outputs.contains(&Self::of_cell(ctx, driver));
        if is_dedicated {
            Reach::Any
        } else {
            Reach::Routing
        }
    }

    /// What joins `driver` to the users of `net` outside its site, which holds `sinks` of them.
    fn exit(
        &self,
        ctx: &Context,
        net: NetId,
        driver: CellPin,
        sinks: &[(Wire, Reach)],
    ) -> Option<Reach> {
        let net = ctx.net(net);
        let leaves = net.connected_users().take(sinks.len() + 1).count() > sinks.len();
        if !leaves {
            return None;
        }
        if !self.outputs.contains(&Self::of_cell(ctx, driver)) {
            return Some(Reach::Routing);
        }
        let routed_here = sinks
            .iter()
            .filter(|&&(_, entry)| entry == Reach::Routing)
            .count();
        let routed = net
            .connected_users()
            .filter(|&user| self.entry(ctx, driver, user) == Reach::Routing);
        if routed.take(routed_here + 1).count() > routed_here {
            Some(Reach::Routing)
        } else {
            Some(Reach::Any)
        }
    }
}

/// The entries and exits of the sites of each tile type that the general routing reaches in no
/// tile of the type.
fn dedicated_wires(ctx: &Context) -> Vec<FxHashSet<Wire>> {
    let chipdb = ctx.chipdb();
    let mut unrouted: Vec<Vec<(Wire, Direction)>> = (0..chipdb.num_tile_types() as i32)
        .map(|index| ctx.device().tile_type(index).site_wires.ends().collect())
        .collect();
    for tile in 0..chipdb.num_tiles() {
        let ends = &mut unrouted[chipdb.tile_type_index(tile) as usize];
        ends.retain(|&(wire, direction)| {
            !meets_general_routing(ctx, WireId::new(tile, wire), direction)
        });
    }
    unrouted
        .into_iter()
        .map(|ends| ends.into_iter().map(|(wire, _)| wire).collect())
        .collect()
}

impl SiteRouter {
    pub fn new(ctx: &Context) -> Self {
        let tile_types: Box<[Option<TileSites>]> = (0..)
            .zip(dedicated_wires(ctx))
            .map(|(tt_idx, dedicated)| TileSites::new(ctx, tt_idx, dedicated))
            .collect();
        let dedicated = DedicatedPins::new(ctx, &tile_types);
        Self {
            tile_types,
            dedicated,
        }
    }

    /// `isBelLocationValid` for a BEL. A BEL outside every site is valid.
    pub fn is_valid(&self, ctx: &Context, bel: BelId) -> bool {
        let tile = bel.tile();
        let tile_type = ctx.chipdb().tile_type_index(tile);
        let Some(sites) = &self.tile_types[tile_type as usize] else {
            return true;
        };
        let Some(site_bel) = &sites.bels[bel.index() as usize] else {
            return true;
        };
        let bound: Vec<(&SiteBel, CellId)> =
            sites.bound_bels(ctx, tile, site_bel.place.site).collect();
        let Some(variant) = site_variant(bound.iter().map(|(bel, _)| bel.place.variant)) else {
            return false;
        };
        let mut nets: FxHashMap<NetId, SiteNet> = FxHashMap::default();
        for &(bel, cell_id) in &bound {
            let cell = ctx.design.cell(cell_id);
            for pin in &bel.pins {
                let port = ctx.device().pin_port(ctx, cell_id, pin.name);
                let Some(net_id) = cell.port_net(port) else {
                    continue;
                };
                let net = ctx.design.net(net_id);
                let Some(driver) = net.driver() else {
                    continue;
                };
                let site_net = nets.entry(net_id).or_default();
                let here = CellPin::new(cell_id, port);
                if driver != here {
                    let entry = self.dedicated.entry(ctx, driver, here);
                    site_net.sinks.push((pin.wire, entry));
                } else if site_net.driver.replace(pin.wire).is_some() {
                    return false;
                }
            }
        }
        let nets: Vec<SiteNet> = nets
            .into_iter()
            .map(|(net_id, mut site_net)| {
                if let Some(driver) = ctx.design.net(net_id).driver() {
                    site_net.exit = self.dedicated.exit(ctx, net_id, driver, &site_net.sinks);
                }
                site_net
            })
            .collect();
        let mut verdicts = sites.verdicts.lock().expect("site verdict cache lock");
        *verdicts
            .entry(SiteShape::new(variant, &nets))
            .or_insert_with(|| {
                let problem = SiteProblem {
                    wires: &ctx.device().tile_type(tile_type).site_wires,
                    dedicated: &sites.dedicated,
                    variant,
                };
                route_site(
                    &problem,
                    &nets,
                    &mut sites.routes.lock().expect("site route cache lock"),
                )
            })
    }

    /// `checkPipAvail`: false for a site-internal pip of variant `v > 0` unless its site is
    /// configured in variant `v`, for a pip through a LUT slot that holds a cell, for a pip that
    /// the device section blocks, and for one that permutes an address of a memory LUT,
    /// whose reads and writes must agree on it.
    #[inline]
    pub fn check_pip_avail(&self, ctx: &Context, pip: PipId) -> bool {
        let tile = pip.tile();
        let tile_type = ctx.chipdb().tile_type_index(tile);
        let Some(sites) = &self.tile_types[tile_type as usize] else {
            return true;
        };
        match sites.pip_rules.get(pip.index() as usize) {
            None | Some(PipRule::Always) => true,
            Some(PipRule::Never) => false,
            Some(PipRule::InVariant(place)) => {
                let bound = sites.bound_bels(ctx, tile, place.site);
                site_variant(bound.map(|(bel, _)| bel.place.variant)) == Some(place.variant)
            }
            Some(PipRule::Permutes(wire)) => !sites.memory_addresses[wire].iter().any(|&bel| {
                let cell = ctx.conflicting_bel_cell(BelId::new(tile, bel));
                cell.is_some_and(|cell| ctx.device().uses_write_port(ctx, cell))
            }),
            Some(&PipRule::RoutesThrough(slot)) => ctx.device().tile_type(tile_type).slots
                [usize::from(slot)]
            .bels
            .iter()
            .all(|&lut| ctx.conflicting_bel_cell(BelId::new(tile, lut)).is_none()),
        }
    }
}

fn cached_routes(problem: &SiteProblem, cache: &mut RouteCache, key: RouteKey) -> Arc<[Route]> {
    Arc::clone(cache.entry(key).or_insert_with(|| {
        match key {
            RouteKey::Sink {
                sink,
                driver,
                entry,
                ..
            } => problem.sink_routes(sink, driver, entry).into(),
            RouteKey::Exit { driver, exit, .. } => problem.exit_routes(driver, exit).into(),
            RouteKey::Driver(driver) => [Route {
                wires: vec![driver],
                via_entry: false,
            }]
            .into(),
        }
    }))
}

fn route_site(problem: &SiteProblem, nets: &[SiteNet], cache: &mut RouteCache) -> bool {
    let variant = problem.variant;
    let mut demands = Vec::new();
    let mut exits = Vec::new();
    for (net, pins) in nets.iter().enumerate() {
        for &(sink, entry) in &pins.sinks {
            let routes = cached_routes(
                problem,
                cache,
                RouteKey::Sink {
                    variant,
                    sink,
                    driver: pins.driver,
                    entry,
                },
            );
            if routes.is_empty() {
                return false;
            }
            demands.push(Demand {
                net,
                kind: DemandKind::Sink,
                routes,
            });
        }
        if let Some(driver) = pins.driver {
            demands.push(Demand {
                net,
                kind: DemandKind::Sink,
                routes: cached_routes(problem, cache, RouteKey::Driver(driver)),
            });
            let mut leave = |exit: Reach, forced: bool| {
                let key = RouteKey::Exit {
                    variant,
                    driver,
                    exit,
                };
                exits.push(Demand {
                    net,
                    kind: DemandKind::Exit { forced },
                    routes: cached_routes(problem, cache, key),
                });
            };
            if pins.exit == Some(Reach::Any) {
                leave(Reach::Any, true);
            }
            leave(Reach::Routing, pins.exit == Some(Reach::Routing));
        }
    }
    let is_stuck = |exit: &Demand| {
        matches!(exit.kind, DemandKind::Exit { forced: true }) && exit.routes.is_empty()
    };
    if exits.iter().any(is_stuck) {
        return false;
    }
    demands.sort_by_key(|demand| demand.routes.len());
    demands.append(&mut exits);
    Search {
        demands: &demands,
        occupancy: FxHashMap::default(),
        entry_routes: FxHashMap::default(),
    }
    .solve(0)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    const FABRIC: Wire = 0;
    const AX: Wire = 1;
    const O6: Wire = 2;
    const O5: Wire = 3;
    const FF_D: Wire = 4;
    const FF5_D: Wire = 5;
    const A: Wire = 6;
    const AMUX: Wire = 7;
    const FF5_Q: Wire = 8;
    const CARRY_OUT: Wire = 9;
    const CARRY_IN: Wire = 10;
    const CARRY_INIT: Wire = 11;

    fn internal(variant: u8, src: Wire, dst: Wire) -> (PipClass, [Wire; 2]) {
        let place = SitePlace { site: 0, variant };
        (PipClass::SiteInternal(place), [src, dst])
    }

    fn letter_a_pips() -> Vec<(PipClass, [Wire; 2])> {
        let internal = |src, dst| internal(0, src, dst);
        vec![
            (PipClass::SiteEntry, [FABRIC, AX]),
            (PipClass::SiteExit, [A, FABRIC]),
            (PipClass::SiteExit, [AMUX, FABRIC]),
            internal(O6, A),
            internal(O6, AMUX),
            internal(O6, FF_D),
            internal(O5, AMUX),
            internal(O5, FF_D),
            internal(O5, FF5_D),
            internal(AX, FF_D),
            internal(AX, FF5_D),
            internal(FF5_Q, AMUX),
        ]
    }

    fn site_wires(pips: impl IntoIterator<Item = (PipClass, [Wire; 2])>) -> SiteWires {
        let mut wires = SiteWires::default();
        for (class, ends) in pips {
            wires.add(class, ends);
        }
        wires
    }

    fn letter_a() -> SiteWires {
        site_wires(letter_a_pips())
    }

    fn net(driver: Option<Wire>, sinks: &[Wire], users: usize) -> SiteNet {
        SiteNet {
            driver,
            sinks: sinks.iter().map(|&sink| (sink, Reach::Routing)).collect(),
            exit: (users > sinks.len()).then_some(Reach::Routing),
        }
    }

    fn routes_alone(wires: &SiteWires, dedicated: &[Wire], nets: &[SiteNet]) -> bool {
        let problem = SiteProblem {
            wires,
            dedicated: &dedicated.iter().copied().collect(),
            variant: 0,
        };
        route_site(&problem, nets, &mut RouteCache::default())
    }

    #[rstest]
    #[case::two_ff_need_x_with_different_nets(vec![net(None, &[FF_D], 1), net(None, &[FF5_D], 1)], false)]
    #[case::two_ff_share_x_net(vec![net(None, &[FF_D, FF5_D], 2)], true)]
    #[case::ff_d_from_own_lut6(vec![net(Some(O6), &[FF_D], 1), net(None, &[FF5_D], 1)], true)]
    #[case::lut6_feeds_ff_and_leaves(vec![net(Some(O6), &[FF_D], 3)], true)]
    #[case::o5_leaves_while_5ff_q_leaves(vec![net(Some(O5), &[], 1), net(Some(FF5_Q), &[], 1)], false)]
    #[case::o5_feeds_5ff_and_leaves_while_5ff_q_leaves(vec![net(Some(O5), &[FF5_D], 2), net(Some(FF5_Q), &[], 1)], false)]
    #[case::o5_feeds_only_5ff(vec![net(Some(O5), &[FF5_D], 1), net(Some(FF5_Q), &[], 1)], true)]
    fn letter_routability(#[case] nets: Vec<SiteNet>, #[case] routable: bool) {
        assert_eq!(routes_alone(&letter_a(), &[], &nets), routable);
    }

    #[rstest]
    #[case::next_carry_beside_the_sum(Some(Reach::Any), true, true)]
    #[case::routing_beside_the_sum(Some(Reach::Routing), true, false)]
    #[case::routing_alone(Some(Reach::Routing), false, true)]
    fn a_dedicated_exit_serves_only_the_pins_it_joins(
        #[case] carry_exit: Option<Reach>,
        #[case] sum_leaves: bool,
        #[case] routable: bool,
    ) {
        let wires = site_wires(letter_a_pips().into_iter().chain([
            (PipClass::SiteExit, [CARRY_OUT, FABRIC]),
            internal(0, CARRY_OUT, AMUX),
        ]));
        let carry = SiteNet {
            exit: carry_exit,
            ..net(Some(CARRY_OUT), &[], 0)
        };
        let sum = net(Some(FF5_Q), &[], usize::from(sum_leaves));
        assert_eq!(routes_alone(&wires, &[CARRY_OUT], &[carry, sum]), routable);
    }

    #[rstest]
    #[case::carry_beside_ax(Reach::Any, true, true)]
    #[case::routed_net_beside_ax(Reach::Routing, true, false)]
    #[case::routed_net_alone(Reach::Routing, false, true)]
    fn a_dedicated_entry_serves_only_the_pins_it_joins(
        #[case] entry: Reach,
        #[case] ax_is_taken: bool,
        #[case] routable: bool,
    ) {
        let wires = site_wires(letter_a_pips().into_iter().chain([
            (PipClass::SiteEntry, [FABRIC, CARRY_IN]),
            internal(0, CARRY_IN, CARRY_INIT),
            internal(0, AX, CARRY_INIT),
        ]));
        let mut nets = vec![SiteNet {
            driver: None,
            sinks: vec![(CARRY_INIT, entry)],
            exit: None,
        }];
        if ax_is_taken {
            nets.push(net(None, &[FF_D], 1));
        }
        assert_eq!(routes_alone(&wires, &[CARRY_IN], &nets), routable);
    }

    #[rstest]
    #[case::variant_zero_first(&[0, 1, 0, 1])]
    #[case::variant_one_first(&[1, 0, 1, 0])]
    fn shared_route_cache_keeps_variant_verdicts(#[case] variants: &[u8]) {
        let wires = site_wires(letter_a_pips().into_iter().chain([internal(1, O5, A)]));
        let nets = [net(Some(O5), &[], 1), net(Some(FF5_Q), &[], 1)];
        let dedicated = FxHashSet::default();
        let mut cache = RouteCache::default();
        for &variant in variants {
            assert_eq!(
                route_site(
                    &SiteProblem {
                        wires: &wires,
                        dedicated: &dedicated,
                        variant
                    },
                    &nets,
                    &mut cache
                ),
                variant == 1,
                "variant {variant}"
            );
        }
    }

    #[rstest]
    #[case::two_ff_need_x_with_different_nets(vec![net(None, &[FF_D], 1), net(None, &[FF5_D], 1)])]
    #[case::two_ff_share_x_net(vec![net(None, &[FF_D, FF5_D], 2)])]
    #[case::ff_d_from_own_lut6(vec![net(Some(O6), &[FF_D], 1), net(None, &[FF5_D], 1)])]
    #[case::o5_feeds_5ff_and_leaves_while_5ff_q_leaves(vec![net(Some(O5), &[FF5_D], 2), net(Some(FF5_Q), &[], 1)])]
    #[case::o5_feeds_only_5ff(vec![net(Some(O5), &[FF5_D], 1), net(Some(FF5_Q), &[], 1)])]
    fn site_shape_ignores_net_and_sink_order(#[case] nets: Vec<SiteNet>) {
        let reordered: Vec<SiteNet> = nets
            .iter()
            .rev()
            .map(|net| SiteNet {
                driver: net.driver,
                sinks: net.sinks.iter().rev().copied().collect(),
                exit: net.exit,
            })
            .collect();
        let verdict = |nets: &[SiteNet]| routes_alone(&letter_a(), &[], nets);
        assert!(SiteShape::new(0, &nets) == SiteShape::new(0, &reordered));
        assert_eq!(verdict(&nets), verdict(&reordered));
    }
}
