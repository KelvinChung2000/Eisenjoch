//! Site routability read from the chipdb's site pips, after upstream `fpga_interchange/site_router.cc`.
//! A site is legal when every net on a bound BEL pin reaches its in-site pins over site wires,
//! no site wire carries two nets, and a net with users elsewhere reaches a site exit.
//! LUT A pins are site entries, so the site router skips them and the LUT pair rule decides.

use std::sync::{Arc, Mutex};

use rustc_hash::FxHashMap;

use super::xc7_lut::{LutBel, LutPin, LutPorts, LUT_CELL_TYPE};
use super::Context;
use crate::chipdb::{BelDataPod, BelId, ChipDb, PipDataPod, PipId, RelPtr, SiteKey, XILINX_UARCH};
use crate::common::IdString;
use crate::netlist::{CellId, NetId};

type Wire = i32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum XilinxPipClass {
    TileRouting,
    SiteEntry,
    SiteExit,
    SiteInternal,
    LutPermutation,
    LutRoutethru,
    ConstDriver,
    Unroutable,
}

impl XilinxPipClass {
    pub(crate) fn from_flags(flags: u32) -> Self {
        match flags {
            0 => Self::TileRouting,
            1 => Self::SiteEntry,
            2 => Self::SiteExit,
            3 => Self::SiteInternal,
            4 => Self::LutPermutation,
            5 => Self::LutRoutethru,
            6 => Self::ConstDriver,
            7 => Self::Unroutable,
            other => {
                panic!("pip flags {other} is not an XlnxPipType of the Himbächel xilinx uarch")
            }
        }
    }
}

#[derive(Clone, Copy)]
#[repr(C, packed)]
struct XlnxPipExtraData {
    site_key: i32,
    _bel_name: i32,
    pip_config: i32,
}

fn pip_extra_data(extra_data: &RelPtr<u8>) -> XlnxPipExtraData {
    assert!(
        !extra_data.is_null(),
        "Himbächel xilinx site pip has no XlnxPipExtraDataPOD"
    );
    unsafe { extra_data.get().cast::<XlnxPipExtraData>().read_unaligned() }
}

/// A Himbächel xilinx LUT permutation pip: tile input `from` drives LUT input `to` of `eighth`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct LutPermutationPip {
    pub eighth: u8,
    pub from: u8,
    pub to: u8,
}

impl LutPermutationPip {
    fn decode(pip: &PipDataPod) -> Self {
        let config = pip_extra_data(&pip.extra_data).pip_config;
        Self {
            eighth: config_nibble(config, 8),
            from: config_nibble(config, 4),
            to: config_nibble(config, 0),
        }
    }

    fn is_identity(self) -> bool {
        self.from == self.to
    }
}

fn config_nibble(config: i32, shift: u32) -> u8 {
    ((config >> shift) & 0xF) as u8
}

/// Decode `pip` as a LUT permutation pip; `None` for every other pip class.
pub(crate) fn lut_permutation_pip(chipdb: &ChipDb, pip: PipId) -> Option<LutPermutationPip> {
    let info = chipdb.pip_info(pip);
    (XilinxPipClass::from_flags(info.flags) == XilinxPipClass::LutPermutation)
        .then(|| LutPermutationPip::decode(info))
}

#[derive(Clone, Copy)]
struct SitePip {
    wire: Wire,
    variant: u8,
}

#[derive(Default)]
struct SiteWire {
    uphill: Vec<SitePip>,
    downhill: Vec<SitePip>,
    entry: bool,
    exit: bool,
}

struct BelPin {
    name: IdString,
    wire: Wire,
}

struct SiteBel {
    site: u16,
    variant: u8,
    pins: Box<[BelPin]>,
}

#[derive(Default)]
struct TileSites {
    wires: FxHashMap<Wire, SiteWire>,
    bels: Box<[Option<SiteBel>]>,
    site_bels: FxHashMap<u16, Vec<i32>>,
    pip_rules: Box<[PipRule]>,
    /// The LUT BELs with a write address on each wire, or a read address beside one.
    memory_addresses: FxHashMap<Wire, Vec<i32>>,
    routes: Mutex<RouteCache>,
    verdicts: Mutex<FxHashMap<SiteShape, bool>>,
}

/// The site of a site-internal pip.
pub(crate) fn site_of_pip(pip: &PipDataPod) -> Option<SiteKey> {
    SiteKey::unpack(pip_extra_data(&pip.extra_data).site_key)
}

/// The 6LUT and 5LUT BELs of each LUT slot of a tile type, by the slot's `eighth`.
struct LutSlots(FxHashMap<u8, [i32; 2]>);

impl LutSlots {
    fn new(chipdb: &ChipDb, bels: &[BelDataPod]) -> Self {
        let mut slots: FxHashMap<u8, [Option<i32>; 2]> = FxHashMap::default();
        for (index, bel) in bels.iter().enumerate() {
            if chipdb.constid_str(bel.bel_type()) != Some(LUT_CELL_TYPE) {
                continue;
            }
            let z = i32::from(bel.z());
            let slot = slots.entry((z >> 4) as u8).or_default();
            slot[LutBel::of_z(z) as usize] = Some(index as i32);
        }
        let paired = slots.into_iter().map(|(eighth, luts)| {
            let luts = luts.map(|lut| lut.expect("a LUT slot has a 6LUT and a 5LUT"));
            (eighth, luts)
        });
        Self(paired.collect())
    }
}

/// The LUT slot that upstream keeps for the ground driver of the slice.
const GROUND_EIGHTH: u8 = 0;
/// Bit 0 of a route-through `pip_config`: the pip ends at the output mux, which upstream refuses.
const TO_OUTPUT_MUX: i32 = 1;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum PipRule {
    Always,
    InVariant(SiteKey),
    Permutes(Wire),
    /// The pip passes a net through a LUT slot, so neither of these LUT BELs may hold a cell.
    RoutesThrough([i32; 2]),
    Never,
}

impl PipRule {
    fn new(pip: &PipDataPod, luts: &LutSlots) -> Self {
        match XilinxPipClass::from_flags(pip.flags) {
            XilinxPipClass::SiteInternal => match site_of_pip(pip) {
                Some(key) if key.variant > 0 => Self::InVariant(key),
                _ => Self::Always,
            },
            XilinxPipClass::Unroutable => Self::Never,
            XilinxPipClass::LutPermutation if !LutPermutationPip::decode(pip).is_identity() => {
                Self::Permutes(pip.dst_wire)
            }
            XilinxPipClass::LutRoutethru => {
                let config = pip_extra_data(&pip.extra_data).pip_config;
                match (config_nibble(config, 8), config & 1) {
                    (GROUND_EIGHTH, _) | (_, TO_OUTPUT_MUX) => Self::Never,
                    (eighth, _) => Self::RoutesThrough(luts.0[&eighth]),
                }
            }
            _ => Self::Always,
        }
    }

    fn variant(self) -> u8 {
        match self {
            Self::InVariant(key) => key.variant,
            Self::Always | Self::Permutes(_) | Self::RoutesThrough(_) | Self::Never => 0,
        }
    }
}

struct ClassifiedPip {
    class: XilinxPipClass,
    src: Wire,
    dst: Wire,
    variant: u8,
}

fn site_wires(pips: impl IntoIterator<Item = ClassifiedPip>) -> FxHashMap<Wire, SiteWire> {
    let mut wires: FxHashMap<Wire, SiteWire> = FxHashMap::default();
    for ClassifiedPip {
        class,
        src,
        dst,
        variant,
    } in pips
    {
        match class {
            XilinxPipClass::SiteEntry | XilinxPipClass::LutPermutation => {
                wires.entry(dst).or_default().entry = true;
            }
            XilinxPipClass::SiteExit => wires.entry(src).or_default().exit = true,
            XilinxPipClass::SiteInternal => {
                wires
                    .entry(dst)
                    .or_default()
                    .uphill
                    .push(SitePip { wire: src, variant });
                wires
                    .entry(src)
                    .or_default()
                    .downhill
                    .push(SitePip { wire: dst, variant });
            }
            XilinxPipClass::TileRouting
            | XilinxPipClass::LutRoutethru
            | XilinxPipClass::ConstDriver
            | XilinxPipClass::Unroutable => {}
        }
    }
    wires
}

impl TileSites {
    fn new(ctx: &Context, tt_idx: i32) -> Option<Self> {
        let chipdb = ctx.chipdb();
        let tile_type = chipdb.tile_type_by_index(tt_idx);
        let pips = tile_type.pips.get();
        let luts = LutSlots::new(chipdb, tile_type.bels.get());
        let mut pip_rules: Vec<PipRule> = pips.iter().map(|pip| PipRule::new(pip, &luts)).collect();
        let wires = site_wires(
            pips.iter()
                .zip(&pip_rules)
                .map(|(pip, rule)| ClassifiedPip {
                    class: XilinxPipClass::from_flags(pip.flags),
                    src: pip.src_wire,
                    dst: pip.dst_wire,
                    variant: rule.variant(),
                }),
        );
        let memory_addresses = memory_addresses(ctx, tt_idx);
        for rule in &mut pip_rules {
            if matches!(rule, PipRule::Permutes(wire) if !memory_addresses.contains_key(wire)) {
                *rule = PipRule::Always;
            }
        }
        if pip_rules.iter().all(|&rule| rule == PipRule::Always) {
            pip_rules.clear();
        }
        if wires.is_empty() && pip_rules.is_empty() {
            return None;
        }
        let pin_name = |constid: i32| {
            chipdb
                .constid_str(constid)
                .expect("chipdb BEL pin name has no constid string")
        };
        let bels: Box<[Option<SiteBel>]> = tile_type
            .bels
            .get()
            .iter()
            .map(|bel| {
                let key = SiteKey::unpack(bel.site)?;
                let is_lut = chipdb.constid_str(bel.bel_type()) == Some(LUT_CELL_TYPE);
                let pins = bel
                    .pins
                    .get()
                    .iter()
                    .filter(|pin| wires.contains_key(&pin.wire()))
                    .filter(|pin| !is_lut || LutPin::of(pin_name(pin.name())) != LutPin::Input)
                    .map(|pin| BelPin {
                        name: ctx.id(pin_name(pin.name())),
                        wire: pin.wire(),
                    })
                    .collect::<Box<[BelPin]>>();
                (!pins.is_empty()).then_some(SiteBel {
                    site: key.site,
                    variant: key.variant,
                    pins,
                })
            })
            .collect();
        let mut site_bels: FxHashMap<u16, Vec<i32>> = FxHashMap::default();
        for (index, bel) in bels.iter().enumerate() {
            if let Some(bel) = bel {
                site_bels.entry(bel.site).or_default().push(index as i32);
            }
        }
        Some(Self {
            wires,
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
    let chipdb = ctx.chipdb();
    let name = |constid: i32| chipdb.constid_str(constid).unwrap_or_default();
    let mut addresses: FxHashMap<Wire, Vec<i32>> = FxHashMap::default();
    let bels = chipdb.tile_type_by_index(tt_idx).bels.get().iter();
    for (index, bel) in bels
        .enumerate()
        .filter(|(_, bel)| name(bel.bel_type()) == LUT_CELL_TYPE)
    {
        let role = |pin: i32| LutPin::of(name(pin));
        let pins = bel.pins.get();
        if !pins.iter().any(|pin| role(pin.name()) == LutPin::WritePort) {
            continue;
        }
        let is_address = |pin: i32| name(pin).starts_with(['A', 'W']) && name(pin) != "WE";
        for pin in pins.iter().filter(|pin| is_address(pin.name())) {
            addresses.entry(pin.wire()).or_default().push(index as i32);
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
    wires: &'a FxHashMap<Wire, SiteWire>,
    variant: u8,
}

impl SiteProblem<'_> {
    fn usable(&self, pip: &SitePip) -> bool {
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
        next: impl Fn(&SiteWire) -> &[SitePip],
        end: impl Fn(Wire, &SiteWire) -> Option<bool>,
    ) -> Vec<Route> {
        let mut routes = Vec::new();
        self.search(&mut vec![start], &next, &end, &mut routes);
        routes
    }

    fn search(
        &self,
        path: &mut Vec<Wire>,
        next: &impl Fn(&SiteWire) -> &[SitePip],
        end: &impl Fn(Wire, &SiteWire) -> Option<bool>,
        routes: &mut Vec<Route>,
    ) {
        let wire = *path.last().expect("a route search path holds its start");
        let site_wire = &self.wires[&wire];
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

/// The Himbächel xilinx site rules: site routability for `isBelLocationValid` and site
/// variant pip availability for `checkPipAvail`.
pub struct SiteRouter {
    tile_types: Box<[Option<TileSites>]>,
    lut: LutPorts,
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
            .map(|tt_idx| TileSites::new(ctx, tt_idx))
            .collect();
        Self {
            tile_types,
            lut: LutPorts::new(ctx),
        }
    }

    /// `isBelLocationValid` for a BEL of a Himbächel xilinx site.
    pub fn is_valid(&self, ctx: &Context, bel: BelId) -> bool {
        let tile = bel.tile();
        let Some(sites) = &self.tile_types[ctx.chipdb().tile_type_index(tile) as usize] else {
            return true;
        };
        let Some(site_bel) = &sites.bels[bel.index() as usize] else {
            return true;
        };
        let bound: Vec<(&SiteBel, CellId)> = sites.bound_bels(ctx, tile, site_bel.site).collect();
        let Some(variant) = site_variant(bound.iter().map(|(bel, _)| bel.variant)) else {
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
                    wires: &sites.wires,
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
    /// the chipdb marks as unroutable, and for one that permutes an address of a memory LUT,
    /// whose reads and writes must agree on it.
    #[inline]
    pub fn check_pip_avail(&self, ctx: &Context, pip: PipId) -> bool {
        let tile = pip.tile();
        let Some(sites) = &self.tile_types[ctx.chipdb().tile_type_index(tile) as usize] else {
            return true;
        };
        match sites.pip_rules.get(pip.index() as usize) {
            None | Some(PipRule::Always) => true,
            Some(PipRule::Never) => false,
            Some(PipRule::InVariant(key)) => {
                let bound = sites.bound_bels(ctx, tile, key.site);
                site_variant(bound.map(|(bel, _)| bel.variant)) == Some(key.variant)
            }
            Some(PipRule::Permutes(wire)) => !sites.memory_addresses[wire].iter().any(|&bel| {
                let cell = ctx.conflicting_bel_cell(BelId::new(tile, bel));
                cell.is_some_and(|cell| self.lut.uses_write_port(ctx, cell))
            }),
            Some(PipRule::RoutesThrough(luts)) => luts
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

    fn letter_a_pips() -> Vec<ClassifiedPip> {
        let pip = |class, src, dst| ClassifiedPip {
            class,
            src,
            dst,
            variant: 0,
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

    fn letter_a() -> FxHashMap<Wire, SiteWire> {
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
        let o5_to_a_in_variant_one = ClassifiedPip {
            class: XilinxPipClass::SiteInternal,
            src: O5,
            dst: A,
            variant: 1,
        };
        let wires = site_wires(letter_a_pips().into_iter().chain([o5_to_a_in_variant_one]));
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
