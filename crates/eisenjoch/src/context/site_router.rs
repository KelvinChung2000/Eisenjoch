//! Site routability read from the chipdb's site pips, after upstream `fpga_interchange/site_router.cc`.
//! A site is legal when every net on a bound BEL pin reaches its in-site pins over site wires,
//! no site wire carries two nets, and a net with users elsewhere reaches a site exit.
//! LUT A pins are site entries, so the site router skips them and the LUT pair rule decides.

use std::sync::{Arc, Mutex};

use rustc_hash::FxHashMap;

use super::site_links::{dedicated_pins, SiteLinks};
use super::site_model::{Exit, LogicBel, PipRule, SiteModel, SiteWire, SiteWiring};
use super::xc7_lut::LutPorts;
use super::{BucketPin, Context};
use crate::chipdb::{BelId, PipId, XILINX_UARCH};
use crate::netlist::{CellId, CellPin, NetId};

/// The sites of one tile type with the routes and verdicts found so far.
struct TileSites {
    model: SiteModel,
    routes: Mutex<RouteCache>,
    verdicts: Mutex<FxHashMap<SiteShape, bool>>,
}

impl TileSites {
    fn bound_bels<'a>(
        &'a self,
        ctx: &'a Context,
        tile: i32,
        site: u16,
    ) -> impl Iterator<Item = (&'a LogicBel, CellId)> + 'a {
        let bels = self.model.logic_bels_of(site);
        bels.filter_map(move |(index, bel)| {
            let cell = ctx.conflicting_bel_cell(BelId::new(tile, index))?;
            Some((bel, cell))
        })
    }
}

/// The variant a site is configured in: that of its bound BELs of nonzero variant, or `0`
/// when it has none. `None` when bound BELs disagree on a nonzero variant.
fn site_variant(bound: impl IntoIterator<Item = u8>) -> Option<u8> {
    let mut variants = bound.into_iter().filter(|&variant| variant != 0);
    let variant = variants.next().unwrap_or(0);
    variants.all(|other| other == variant).then_some(variant)
}

struct Route {
    wires: Vec<SiteWire>,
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

/// Where a net starts inside a site, other than at a site input.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Debug)]
enum Source {
    #[default]
    Outside,
    Driver(SiteWire),
    /// Every site wire that the silicon ties to this `const_value`.
    Constant(i32),
}

impl Source {
    fn is_at(self, wiring: &SiteWiring, wire: SiteWire) -> bool {
        match self {
            Self::Outside => false,
            Self::Driver(driver) => wire == driver,
            Self::Constant(value) => wiring.constant(wire) == Some(value),
        }
    }

    fn driver(self) -> Option<SiteWire> {
        match self {
            Self::Driver(driver) => Some(driver),
            Self::Outside | Self::Constant(_) => None,
        }
    }
}

/// The `const_value` of the wire that drives `net`; `None` for a signal or an unplaced driver.
pub(super) fn net_constant(ctx: &Context, net: NetId) -> Option<i32> {
    let wire = ctx.cell_pin_wire(ctx.design.net(net).driver()?).ok()?;
    let value = ctx.chipdb().wire_info(wire).const_value;
    (value != 0).then_some(value)
}

/// The site routes of one demand, which depend only on the tile type and these fields.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum RouteKey {
    Sink {
        variant: u8,
        sink: SiteWire,
        source: Source,
    },
    Exit {
        variant: u8,
        driver: SiteWire,
        exit: Exit,
    },
    Driver(SiteWire),
}

type RouteCache = FxHashMap<RouteKey, Arc<[Route]>>;

struct SiteProblem<'a> {
    wiring: &'a SiteWiring,
    variant: u8,
}

impl SiteProblem<'_> {
    fn sink_routes(&self, sink: SiteWire, source: Source) -> Vec<Route> {
        let inputs = self.wiring.inputs_reaching(sink, self.variant);
        Self::routes_from(
            sink,
            |wire| self.wiring.sources(wire, self.variant),
            |wire| {
                let at_source = source.is_at(self.wiring, wire);
                (at_source || inputs.contains(&wire)).then_some(!at_source)
            },
        )
    }

    fn exit_routes(&self, driver: SiteWire, exit: Exit) -> Vec<Route> {
        Self::routes_from(
            driver,
            |wire| self.wiring.targets(wire, self.variant),
            |wire| self.wiring.is_exit(wire, exit).then_some(false),
        )
    }

    /// Every simple path from `start` over the wires `next` lists to the first wire where `end`
    /// gives the route's `via_entry`.
    fn routes_from(
        start: SiteWire,
        next: impl Fn(SiteWire) -> Vec<SiteWire>,
        end: impl Fn(SiteWire) -> Option<bool>,
    ) -> Vec<Route> {
        let mut routes = Vec::new();
        search(&mut vec![start], &next, &end, &mut routes);
        routes
    }
}

fn search(
    path: &mut Vec<SiteWire>,
    next: &impl Fn(SiteWire) -> Vec<SiteWire>,
    end: &impl Fn(SiteWire) -> Option<bool>,
    routes: &mut Vec<Route>,
) {
    let wire = *path.last().expect("a route search path holds its start");
    if let Some(via_entry) = end(wire) {
        routes.push(Route {
            wires: path.clone(),
            via_entry,
        });
        return;
    }
    for wire in next(wire) {
        if !path.contains(&wire) {
            path.push(wire);
            search(path, next, end, routes);
            path.pop();
        }
    }
}

/// One net's pins on site wires of one site. `users` counts its valid users, in or out of the
/// site, without the `cascades`: the captive pins of other sites that a dedicated wire reaches.
#[derive(Default)]
struct SiteNet {
    source: Source,
    sinks: Vec<SiteWire>,
    users: usize,
    cascades: usize,
}

impl SiteNet {
    fn forced_exit(&self) -> bool {
        self.users > self.sinks.len()
    }

    /// Whether the driver reaches a dedicated wire that leaves the site.
    fn may_cascade(&self, problem: &SiteProblem, cache: &mut RouteCache) -> bool {
        self.source.driver().is_some_and(|driver| {
            let variant = problem.variant;
            let key = RouteKey::Exit {
                variant,
                driver,
                exit: Exit::Dedicated,
            };
            !cached_routes(problem, cache, key).is_empty()
        })
    }
}

/// Everything [`route_site`] reads from one site's nets: its search is exhaustive,
/// so the verdict does not depend on net order or net identity.
#[derive(PartialEq, Eq, Hash)]
struct SiteShape {
    variant: u8,
    nets: Vec<(Source, Vec<SiteWire>, bool, bool)>,
}

impl SiteShape {
    fn new(variant: u8, nets: &[SiteNet]) -> Self {
        let mut nets: Vec<_> = nets
            .iter()
            .map(|net| {
                let mut sinks = net.sinks.clone();
                sinks.sort_unstable();
                (net.source, sinks, net.forced_exit(), net.cascades > 0)
            })
            .collect();
        nets.sort_unstable();
        Self { variant, nets }
    }
}

struct Search<'a> {
    demands: &'a [Demand],
    occupancy: FxHashMap<SiteWire, (usize, u32)>,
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

/// The Himbächel xilinx site rules: site routability for `isBelLocationValid` and site
/// variant pip availability for `checkPipAvail`.
pub struct SiteRouter {
    tile_types: Box<[Option<TileSites>]>,
    lut: LutPorts,
    links: Arc<SiteLinks>,
}

impl SiteRouter {
    /// Decode the site pips of every tile type. Panics for a chipdb of any other uarch.
    pub fn new(ctx: &Context) -> Self {
        let uarch = ctx.chipdb().uarch();
        assert_eq!(
            uarch, XILINX_UARCH,
            "site pip classes are decoded only for the Himbächel xilinx uarch, not {uarch}"
        );
        let tile_types = (0..ctx.chipdb().num_tile_types() as i32)
            .map(|tile_type| {
                Some(TileSites {
                    model: SiteModel::new(ctx, tile_type)?,
                    routes: Mutex::default(),
                    verdicts: Mutex::default(),
                })
            })
            .collect();
        let mut router = Self {
            tile_types,
            lut: LutPorts::new(ctx),
            links: Arc::default(),
        };
        for (tile_type, pins) in dedicated_pins(ctx, &router) {
            let sites = router.tile_types[tile_type as usize].as_mut();
            let sites = sites.expect("a tile type with a site pin has sites");
            sites.model.wiring.set_dedicated_pins(pins);
        }
        router.links = Arc::new(SiteLinks::new(ctx, &router));
        router
    }

    /// The BEL pins that reach each other without the tile routing.
    pub fn links(&self) -> &Arc<SiteLinks> {
        &self.links
    }

    /// The sites of the tile type of `tile`; `None` when it has none.
    pub fn model(&self, ctx: &Context, tile: i32) -> Option<&SiteModel> {
        self.sites_of(ctx, tile).map(|sites| &sites.model)
    }

    pub(super) fn model_of_type(&self, tile_type: i32) -> Option<&SiteModel> {
        let sites = self.tile_types[tile_type as usize].as_ref();
        sites.map(|sites| &sites.model)
    }

    /// The site wires that `cell` drives on `bel`, with their site and net.
    pub(super) fn driven_wires(
        &self,
        ctx: &Context,
        cell: CellId,
        bel: BelId,
    ) -> Vec<(u16, NetId, SiteWire)> {
        let model = self.model(ctx, bel.tile());
        let Some(logic_bel) = model.and_then(|model| model.logic_bel(bel.index())) else {
            return Vec::new();
        };
        let pins = logic_bel.pins.iter().filter_map(|pin| {
            let port = self.lut.pin_port(ctx, cell, pin.name);
            let net = ctx.design.cell(cell).port_net(port)?;
            let driver = ctx.design.net(net).driver()?;
            let drives = driver.cell == cell && driver.port == port;
            drives.then_some((logic_bel.key.site, net, pin.wire))
        });
        pins.collect()
    }

    fn sites_of(&self, ctx: &Context, tile: i32) -> Option<&TileSites> {
        self.tile_types[ctx.chipdb().tile_type_index(tile) as usize].as_ref()
    }

    /// `isBelLocationValid` for a BEL of a Himbächel xilinx site.
    pub fn is_valid(&self, ctx: &Context, bel: BelId) -> bool {
        let tile = bel.tile();
        let Some(sites) = self.sites_of(ctx, tile) else {
            return true;
        };
        let Some(site_bel) = sites.model.logic_bel(bel.index()) else {
            return true;
        };
        let bound: Vec<(&LogicBel, CellId)> =
            sites.bound_bels(ctx, tile, site_bel.key.site).collect();
        let Some(variant) = site_variant(bound.iter().map(|(bel, _)| bel.key.variant)) else {
            return false;
        };
        let mut nets: FxHashMap<NetId, SiteNet> = FxHashMap::default();
        for &(bel, cell_id) in &bound {
            let cell = ctx.design.cell(cell_id);
            for pin in &bel.pins {
                let port = self.lut.pin_port(ctx, cell_id, pin.name);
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
                } else if site_net.source.driver().is_some() {
                    return false;
                } else {
                    site_net.source = Source::Driver(pin.wire);
                }
            }
        }
        let problem = SiteProblem {
            wiring: &sites.model.wiring,
            variant,
        };
        let nets: Vec<SiteNet> = nets
            .into_iter()
            .map(|(net_id, mut site_net)| {
                let enough = site_net.sinks.len() + 1;
                site_net.users = ctx.net(net_id).connected_users().take(enough).count();
                if site_net.source == Source::Outside {
                    site_net.source = net_constant(ctx, net_id).map_or_default(Source::Constant);
                }
                let mut routes = sites.routes.lock().expect("site route cache lock");
                if site_net.may_cascade(&problem, &mut routes) {
                    let is_here = |user: &CellPin| bound.iter().any(|&(_, cell)| cell == user.cell);
                    let users = ctx.net(net_id).connected_users();
                    let elsewhere = users.filter(|user| !is_here(user));
                    site_net.cascades =
                        elsewhere.filter(|&user| self.is_captive(ctx, user)).count();
                    site_net.users = ctx.net(net_id).connected_users().count() - site_net.cascades;
                }
                site_net
            })
            .collect();
        let mut verdicts = sites.verdicts.lock().expect("site verdict cache lock");
        *verdicts
            .entry(SiteShape::new(variant, &nets))
            .or_insert_with(|| {
                route_site(
                    &problem,
                    &nets,
                    &mut sites.routes.lock().expect("site route cache lock"),
                )
            })
    }

    fn is_captive(&self, ctx: &Context, pin: CellPin) -> bool {
        let captive = self.links.captive_pins();
        captive.contains(&BucketPin::of(ctx, pin))
    }

    /// `checkPipAvail`: false for a site-internal pip of variant `v > 0` unless its site is
    /// configured in variant `v`, for a pip through a LUT slot that holds a cell, for a pip that
    /// the chipdb marks as unroutable, and for one that permutes an address of a memory LUT,
    /// whose reads and writes must agree on it.
    #[inline]
    pub fn check_pip_avail(&self, ctx: &Context, pip: PipId) -> bool {
        let tile = pip.tile();
        let Some(sites) = self.sites_of(ctx, tile) else {
            return true;
        };
        match sites.model.pip_rule(pip.index()) {
            PipRule::Always => true,
            PipRule::Never => false,
            PipRule::InVariant(key) => {
                let bound = sites.bound_bels(ctx, tile, key.site);
                site_variant(bound.map(|(bel, _)| bel.key.variant)) == Some(key.variant)
            }
            PipRule::Permutes(wire) => {
                let mut memories = sites.model.memories_addressed_by(wire).iter();
                !memories.any(|&bel| {
                    let cell = ctx.conflicting_bel_cell(BelId::new(tile, bel));
                    cell.is_some_and(|cell| self.lut.uses_write_port(ctx, cell))
                })
            }
            PipRule::RoutesThrough(luts) => luts
                .iter()
                .all(|&lut| ctx.conflicting_bel_cell(BelId::new(tile, lut)).is_none()),
        }
    }
}

fn cached_routes(problem: &SiteProblem, cache: &mut RouteCache, key: RouteKey) -> Arc<[Route]> {
    Arc::clone(cache.entry(key).or_insert_with(|| {
        match key {
            RouteKey::Sink { sink, source, .. } => problem.sink_routes(sink, source).into(),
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
        for &sink in &pins.sinks {
            let routes = cached_routes(
                problem,
                cache,
                RouteKey::Sink {
                    variant,
                    sink,
                    source: pins.source,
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
        if let Some(driver) = pins.source.driver() {
            let forced = pins.forced_exit();
            let exit_over = |exit| RouteKey::Exit {
                variant,
                driver,
                exit,
            };
            let routes = cached_routes(problem, cache, exit_over(Exit::Routed));
            if forced && routes.is_empty() {
                return false;
            }
            if pins.cascades > 0 {
                exits.push(Demand {
                    net,
                    kind: DemandKind::Exit { forced: true },
                    routes: cached_routes(problem, cache, exit_over(Exit::Dedicated)),
                });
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
    use rustc_hash::FxHashSet;

    use super::*;
    use crate::common::IdString;
    use crate::context::site_model::{SitePip, XilinxPipClass};

    const FABRIC: SiteWire = SiteWire(0);
    const AX: SiteWire = SiteWire(1);
    const O6: SiteWire = SiteWire(2);
    const O5: SiteWire = SiteWire(3);
    const FF_D: SiteWire = SiteWire(4);
    const FF5_D: SiteWire = SiteWire(5);
    const A: SiteWire = SiteWire(6);
    const AMUX: SiteWire = SiteWire(7);
    const FF5_Q: SiteWire = SiteWire(8);
    const TIED: SiteWire = SiteWire(9);
    const CARRY_OUT: SiteWire = SiteWire(10);
    const CARRY_IN: SiteWire = SiteWire(11);
    const CARRY_INIT: SiteWire = SiteWire(12);
    const GND: i32 = 1;
    const VCC: i32 = 2;

    fn letter_a_pips() -> Vec<SitePip> {
        let pip = |class, src, dst| SitePip {
            class,
            src,
            dst,
            variant: 0,
            bel: IdString::EMPTY,
        };
        let internal = |src, dst| pip(XilinxPipClass::SiteInternal, src, dst);
        vec![
            pip(XilinxPipClass::SiteEntry, FABRIC, AX),
            pip(XilinxPipClass::SiteExit, A, FABRIC),
            pip(XilinxPipClass::SiteExit, AMUX, FABRIC),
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

    fn letter_a() -> SiteWiring {
        SiteWiring::new(letter_a_pips())
    }

    fn net(driver: Option<SiteWire>, sinks: &[SiteWire], users: usize) -> SiteNet {
        SiteNet {
            source: driver.map_or_default(Source::Driver),
            sinks: sinks.to_vec(),
            users,
            cascades: 0,
        }
    }

    #[rstest]
    #[case::ff_d(FF_D, &[AX])]
    #[case::ff5_d(FF5_D, &[AX])]
    #[case::output_mux_without_an_input(AMUX, &[])]
    fn inputs_reach_a_wire_through_routing_bels(
        #[case] wire: SiteWire,
        #[case] inputs: &[SiteWire],
    ) {
        assert_eq!(letter_a().inputs_reaching(wire, 0), inputs);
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
        let wiring = letter_a();
        assert_eq!(
            route_site(
                &SiteProblem {
                    wiring: &wiring,
                    variant: 0
                },
                &nets,
                &mut RouteCache::default()
            ),
            routable
        );
    }

    #[rstest]
    #[case::constant_of_the_wire(Source::Constant(GND), true)]
    #[case::the_other_constant(Source::Constant(VCC), false)]
    #[case::signal(Source::Outside, false)]
    fn a_net_enters_at_a_tied_wire_of_its_constant(#[case] source: Source, #[case] routable: bool) {
        let ground_to_ff5_d = SitePip {
            class: XilinxPipClass::SiteInternal,
            src: TIED,
            dst: FF5_D,
            variant: 0,
            bel: IdString::EMPTY,
        };
        let wiring = SiteWiring::new(letter_a_pips().into_iter().chain([ground_to_ff5_d]))
            .with_constants(FxHashMap::from_iter([(TIED, GND)]));
        let holds_ax = net(None, &[FF_D], 1);
        let under_test = SiteNet {
            source,
            ..net(None, &[FF5_D], 1)
        };
        let problem = SiteProblem {
            wiring: &wiring,
            variant: 0,
        };
        assert_eq!(
            route_site(
                &problem,
                &[holds_ax, under_test],
                &mut RouteCache::default()
            ),
            routable
        );
    }

    #[rstest]
    #[case::routed_beside_o5(1, 0, true, false)]
    #[case::cascade_beside_o5(0, 1, true, true)]
    #[case::cascade_and_routed_beside_o5(1, 1, true, false)]
    #[case::cascade_and_routed_alone(1, 1, false, true)]
    fn a_dedicated_exit_serves_only_cascades(
        #[case] users: usize,
        #[case] cascades: usize,
        #[case] o5_leaves: bool,
        #[case] routable: bool,
    ) {
        let pip = |class, src, dst| SitePip {
            class,
            src,
            dst,
            variant: 0,
            bel: IdString::EMPTY,
        };
        let carry = [
            pip(XilinxPipClass::SiteExit, CARRY_OUT, FABRIC),
            pip(XilinxPipClass::SiteInternal, CARRY_OUT, AMUX),
        ];
        let mut wiring = SiteWiring::new(letter_a_pips().into_iter().chain(carry));
        wiring.set_dedicated_pins(FxHashSet::from_iter([CARRY_OUT]));
        let mut nets = vec![SiteNet {
            cascades,
            ..net(Some(CARRY_OUT), &[], users)
        }];
        if o5_leaves {
            nets.push(net(Some(O5), &[], 1));
        }
        let problem = SiteProblem {
            wiring: &wiring,
            variant: 0,
        };
        assert_eq!(
            route_site(&problem, &nets, &mut RouteCache::default()),
            routable
        );
    }

    #[rstest]
    #[case::routed_pin_beside_ax(CARRY_INIT, true, false)]
    #[case::routed_pin_alone(CARRY_INIT, false, true)]
    #[case::captive_pin_beside_ax(CARRY_IN, true, true)]
    fn a_dedicated_entry_serves_only_captive_pins(
        #[case] sink: SiteWire,
        #[case] ax_is_taken: bool,
        #[case] routable: bool,
    ) {
        let pip = |class, src, dst| SitePip {
            class,
            src,
            dst,
            variant: 0,
            bel: IdString::EMPTY,
        };
        let carry = [
            pip(XilinxPipClass::SiteEntry, FABRIC, CARRY_IN),
            pip(XilinxPipClass::SiteInternal, CARRY_IN, CARRY_INIT),
            pip(XilinxPipClass::SiteInternal, AX, CARRY_INIT),
        ];
        let mut wiring = SiteWiring::new(letter_a_pips().into_iter().chain(carry));
        wiring.set_dedicated_pins(FxHashSet::from_iter([CARRY_IN]));
        let mut nets = vec![net(None, &[sink], 1)];
        if ax_is_taken {
            nets.push(net(None, &[FF_D], 1));
        }
        let problem = SiteProblem {
            wiring: &wiring,
            variant: 0,
        };
        assert_eq!(
            route_site(&problem, &nets, &mut RouteCache::default()),
            routable
        );
    }

    #[rstest]
    #[case::variant_zero_first(&[0, 1, 0, 1])]
    #[case::variant_one_first(&[1, 0, 1, 0])]
    fn shared_route_cache_keeps_variant_verdicts(#[case] variants: &[u8]) {
        let o5_to_a_in_variant_one = SitePip {
            class: XilinxPipClass::SiteInternal,
            src: O5,
            dst: A,
            variant: 1,
            bel: IdString::EMPTY,
        };
        let wiring = SiteWiring::new(letter_a_pips().into_iter().chain([o5_to_a_in_variant_one]));
        let nets = [net(Some(O5), &[], 1), net(Some(FF5_Q), &[], 1)];
        let mut cache = RouteCache::default();
        for &variant in variants {
            assert_eq!(
                route_site(
                    &SiteProblem {
                        wiring: &wiring,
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
                    n.source.driver(),
                    &n.sinks.iter().rev().copied().collect::<Vec<_>>(),
                    n.users,
                )
            })
            .collect();
        let wiring = letter_a();
        let verdict = |nets: &[SiteNet]| {
            route_site(
                &SiteProblem {
                    wiring: &wiring,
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
