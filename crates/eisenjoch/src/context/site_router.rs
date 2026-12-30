//! Site routability read from the PIPs inside sites, after upstream `fpga_interchange/site_router.cc`.
//! A site is legal when every net on a bound BEL pin reaches its in-site pins over site wires,
//! no site wire carries two nets, and a net with users elsewhere reaches a site exit.
//! Logical LUT inputs are site entries, so the site router skips them and the LUT pair rule decides.

use std::sync::{Arc, Mutex};

use rustc_hash::FxHashMap;

use super::device::{PipClass, SiteArc, SitePlace, SiteWire, SiteWires, Wire};
use super::luts::LutRole;
use super::Context;
use crate::chipdb::{BelId, PipId};
use crate::common::IdString;
use crate::netlist::{CellId, NetId};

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
    fn new(ctx: &Context, tt_idx: i32) -> Option<Self> {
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
    },
    Exit {
        variant: u8,
        driver: Wire,
    },
    Driver(Wire),
}

type RouteCache = FxHashMap<RouteKey, Arc<[Route]>>;

struct SiteProblem<'a> {
    wires: &'a SiteWires,
    variant: u8,
}

impl SiteProblem<'_> {
    fn usable(&self, pip: &SiteArc) -> bool {
        pip.variant == 0 || pip.variant == self.variant
    }

    fn sink_routes(&self, sink: Wire, driver: Option<Wire>) -> Vec<Route> {
        self.routes_from(
            sink,
            |site_wire| &site_wire.uphill,
            |wire, site_wire| {
                let at_driver = Some(wire) == driver;
                (at_driver || site_wire.entry).then_some(!at_driver)
            },
        )
    }

    fn exit_routes(&self, driver: Wire) -> Vec<Route> {
        self.routes_from(
            driver,
            |site_wire| &site_wire.downhill,
            |_, site_wire| site_wire.exit.then_some(false),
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

/// One net's pins on site wires of one site. `users` counts all its valid users, in or out of the site.
#[derive(Default)]
struct SiteNet {
    driver: Option<Wire>,
    sinks: Vec<Wire>,
    users: usize,
}

impl SiteNet {
    fn forced_exit(&self) -> bool {
        self.users > self.sinks.len()
    }
}

/// Everything [`route_site`] reads from one site's nets: its search is exhaustive,
/// so the verdict does not depend on net order or net identity.
#[derive(PartialEq, Eq, Hash)]
struct SiteShape {
    variant: u8,
    nets: Vec<(Option<Wire>, Vec<Wire>, bool)>,
}

impl SiteShape {
    fn new(variant: u8, nets: &[SiteNet]) -> Self {
        let mut nets: Vec<_> = nets
            .iter()
            .map(|net| {
                let mut sinks = net.sinks.clone();
                sinks.sort_unstable();
                (net.driver, sinks, net.forced_exit())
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
}

impl SiteRouter {
    pub fn new(ctx: &Context) -> Self {
        let tile_types = (0..ctx.chipdb().num_tile_types() as i32)
            .map(|tt_idx| TileSites::new(ctx, tt_idx))
            .collect();
        Self { tile_types }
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
                if !net.has_driver() {
                    continue;
                }
                let site_net = nets.entry(net_id).or_default();
                let drives = net
                    .driver()
                    .is_some_and(|d| d.cell == cell_id && d.port == port);
                if !drives {
                    site_net.sinks.push(pin.wire);
                } else if site_net.driver.replace(pin.wire).is_some() {
                    return false;
                }
            }
        }
        let nets: Vec<SiteNet> = nets
            .into_iter()
            .map(|(net_id, mut site_net)| {
                let enough = site_net.sinks.len() + 1;
                site_net.users = ctx.net(net_id).connected_users().take(enough).count();
                site_net
            })
            .collect();
        let mut verdicts = sites.verdicts.lock().expect("site verdict cache lock");
        *verdicts
            .entry(SiteShape::new(variant, &nets))
            .or_insert_with(|| {
                let problem = SiteProblem {
                    wires: &ctx.device().tile_type(tile_type).site_wires,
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
            RouteKey::Sink { sink, driver, .. } => problem.sink_routes(sink, driver).into(),
            RouteKey::Exit { driver, .. } => problem.exit_routes(driver).into(),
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
        for &sink in &pins.sinks {
            let routes = cached_routes(
                problem,
                cache,
                RouteKey::Sink {
                    variant,
                    sink,
                    driver: pins.driver,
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
            let forced = pins.forced_exit();
            let routes = cached_routes(problem, cache, RouteKey::Exit { variant, driver });
            if forced && routes.is_empty() {
                return false;
            }
            demands.push(Demand {
                net,
                kind: DemandKind::Sink,
                routes: cached_routes(problem, cache, RouteKey::Driver(driver)),
            });
            exits.push(Demand {
                net,
                kind: DemandKind::Exit { forced },
                routes,
            });
        }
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
            sinks: sinks.to_vec(),
            users,
        }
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
        let wires = letter_a();
        assert_eq!(
            route_site(
                &SiteProblem {
                    wires: &wires,
                    variant: 0
                },
                &nets,
                &mut RouteCache::default()
            ),
            routable
        );
    }

    #[rstest]
    #[case::variant_zero_first(&[0, 1, 0, 1])]
    #[case::variant_one_first(&[1, 0, 1, 0])]
    fn shared_route_cache_keeps_variant_verdicts(#[case] variants: &[u8]) {
        let wires = site_wires(letter_a_pips().into_iter().chain([internal(1, O5, A)]));
        let nets = [net(Some(O5), &[], 1), net(Some(FF5_Q), &[], 1)];
        let mut cache = RouteCache::default();
        for &variant in variants {
            assert_eq!(
                route_site(
                    &SiteProblem {
                        wires: &wires,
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
            .map(|n| {
                net(
                    n.driver,
                    &n.sinks.iter().rev().copied().collect::<Vec<_>>(),
                    n.users,
                )
            })
            .collect();
        let wires = letter_a();
        let verdict = |nets: &[SiteNet]| {
            route_site(
                &SiteProblem {
                    wires: &wires,
                    variant: 0,
                },
                nets,
                &mut RouteCache::default(),
            )
        };
        assert!(SiteShape::new(0, &nets) == SiteShape::new(0, &reordered));
        assert_eq!(verdict(&nets), verdict(&reordered));
    }
}
