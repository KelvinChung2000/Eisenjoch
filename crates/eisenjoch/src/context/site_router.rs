//! Site routability read from the chipdb's site pips, after upstream `fpga_interchange/site_router.cc`.
//! A site is legal when every net on a bound BEL pin reaches its in-site pins over site wires,
//! no site wire carries two nets, and a net with users elsewhere reaches a site exit.
//! This subsumes the hand-coded slice rules of upstream `xilinx_place.cc` (X input, MUX output).

use std::sync::Arc;

use rustc_hash::FxHashMap;

use super::{ArchValidityCheck, Context};
use crate::chipdb::BelId;
use crate::common::IdString;
use crate::netlist::{CellId, NetId};

pub const XILINX_UARCH: &str = "xilinx";

type Wire = i32;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum XilinxPipClass {
    TileRouting,
    SiteEntry,
    SiteExit,
    SiteInternal,
    LutPermutation,
    LutRoutethru,
    ConstDriver,
}

impl XilinxPipClass {
    fn from_flags(flags: u32) -> Self {
        match flags {
            0 => Self::TileRouting,
            1 => Self::SiteEntry,
            2 => Self::SiteExit,
            3 => Self::SiteInternal,
            4 => Self::LutPermutation,
            5 => Self::LutRoutethru,
            6 => Self::ConstDriver,
            other => {
                panic!("pip flags {other} is not an XlnxPipType of the Himbächel xilinx uarch")
            }
        }
    }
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
    site_bels: FxHashMap<u16, Box<[i32]>>,
}

struct SiteKey {
    site: u16,
    variant: u8,
}

impl SiteKey {
    fn unpack(packed: i32) -> Option<Self> {
        (packed >= 0).then_some(Self {
            site: ((packed >> 8) & 0xFFFF) as u16,
            variant: (packed & 0xFF) as u8,
        })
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
                wires.entry(dst).or_default().entry = true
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
            | XilinxPipClass::ConstDriver => {}
        }
    }
    wires
}

impl TileSites {
    fn new(ctx: &Context, tt_idx: i32) -> Option<Self> {
        let chipdb = ctx.chipdb();
        let tile_type = chipdb.tile_type_by_index(tt_idx);
        let wires = site_wires(tile_type.pips.get().iter().map(|pip| {
            let class = XilinxPipClass::from_flags(pip.flags);
            let variant = if class == XilinxPipClass::SiteInternal {
                pip_site_variant(&pip.extra_data)
            } else {
                0
            };
            ClassifiedPip {
                class,
                src: pip.src_wire,
                dst: pip.dst_wire,
                variant,
            }
        }));
        if wires.is_empty() {
            return None;
        }
        let pin_id = |constid: i32| {
            ctx.id(chipdb
                .constid_str(constid)
                .expect("chipdb BEL pin name has no constid string"))
        };
        let bels: Box<[Option<SiteBel>]> = tile_type
            .bels
            .get()
            .iter()
            .map(|bel| {
                let key = SiteKey::unpack(bel.site)?;
                let pins = bel
                    .pins
                    .get()
                    .iter()
                    .filter(|pin| wires.contains_key(&pin.wire()))
                    .map(|pin| BelPin {
                        name: pin_id(pin.name()),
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
            site_bels: site_bels
                .into_iter()
                .map(|(site, bels)| (site, bels.into_boxed_slice()))
                .collect(),
        })
    }
}

fn pip_site_variant(extra_data: &crate::chipdb::RelPtr<u8>) -> u8 {
    assert!(
        !extra_data.is_null(),
        "Himbächel xilinx site pip has no XlnxPipExtraDataPOD"
    );
    let site_key = unsafe { (extra_data.get() as *const i32).read_unaligned() };
    SiteKey::unpack(site_key).map_or(0, |key| key.variant)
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
    routes: Vec<Route>,
}

struct SiteProblem<'a> {
    wires: &'a FxHashMap<Wire, SiteWire>,
    variant: u8,
}

impl SiteProblem<'_> {
    fn usable(&self, pip: &SitePip) -> bool {
        pip.variant == 0 || pip.variant == self.variant
    }

    fn sink_routes(&self, sink: Wire, driver: Option<Wire>) -> Vec<Route> {
        let mut routes = Vec::new();
        let mut path = vec![sink];
        self.search_uphill(&mut path, driver, &mut routes);
        routes
    }

    fn search_uphill(&self, path: &mut Vec<Wire>, driver: Option<Wire>, routes: &mut Vec<Route>) {
        let wire = *path.last().expect("route search path starts at the sink");
        let site_wire = &self.wires[&wire];
        if Some(wire) == driver || site_wire.entry {
            routes.push(Route {
                wires: path.clone(),
                via_entry: Some(wire) != driver,
            });
            return;
        }
        for pip in site_wire.uphill.iter().filter(|pip| self.usable(pip)) {
            if path.contains(&pip.wire) {
                continue;
            }
            path.push(pip.wire);
            self.search_uphill(path, driver, routes);
            path.pop();
        }
    }

    fn exit_routes(&self, driver: Wire) -> Vec<Route> {
        let mut routes = Vec::new();
        let mut path = vec![driver];
        self.search_downhill(&mut path, &mut routes);
        routes
    }

    fn search_downhill(&self, path: &mut Vec<Wire>, routes: &mut Vec<Route>) {
        let wire = *path.last().expect("route search path starts at the driver");
        let site_wire = &self.wires[&wire];
        if site_wire.exit {
            routes.push(Route {
                wires: path.clone(),
                via_entry: false,
            });
            return;
        }
        for pip in site_wire.downhill.iter().filter(|pip| self.usable(pip)) {
            if path.contains(&pip.wire) {
                continue;
            }
            path.push(pip.wire);
            self.search_downhill(path, routes);
            path.pop();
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
        for route in &demand.routes {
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

struct SiteRouter {
    tile_types: Box<[Option<TileSites>]>,
}

impl SiteRouter {
    fn new(ctx: &Context) -> Self {
        let uarch = ctx.chipdb().uarch();
        assert_eq!(
            uarch, XILINX_UARCH,
            "site pip classes are decoded only for the Himbächel xilinx uarch, not {uarch}"
        );
        let tile_types = (0..ctx.chipdb().num_tile_types() as i32)
            .map(|tt_idx| TileSites::new(ctx, tt_idx))
            .collect();
        Self { tile_types }
    }

    fn is_valid(&self, ctx: &Context, bel: BelId) -> bool {
        let tile = bel.tile();
        let Some(sites) = &self.tile_types[ctx.chipdb().tile_type_index(tile) as usize] else {
            return true;
        };
        let Some(site_bel) = &sites.bels[bel.index() as usize] else {
            return true;
        };
        let bound: Vec<(&SiteBel, CellId)> = sites.site_bels[&site_bel.site]
            .iter()
            .filter_map(|&index| {
                let cell = ctx.bel_slot(BelId::new(tile, index)).copied().flatten()?;
                Some((
                    sites.bels[index as usize]
                        .as_ref()
                        .expect("site_bels lists only site BELs"),
                    cell,
                ))
            })
            .collect();
        let mut variants = bound
            .iter()
            .map(|(bel, _)| bel.variant)
            .filter(|&variant| variant != 0);
        let variant = variants.next().unwrap_or(0);
        if variants.any(|other| other != variant) {
            return false;
        }
        let mut nets: FxHashMap<NetId, SiteNet> = FxHashMap::default();
        for &(bel, cell_id) in &bound {
            let cell = ctx.design.cell(cell_id);
            for pin in &bel.pins {
                let Some(net_id) = cell.port_net(pin.name) else {
                    continue;
                };
                let net = ctx.design.net(net_id);
                if !net.has_driver() {
                    continue;
                }
                let site_net = nets.entry(net_id).or_insert_with(|| SiteNet {
                    users: net.users().iter().filter(|user| user.is_valid()).count(),
                    ..SiteNet::default()
                });
                let drives = net
                    .driver()
                    .is_some_and(|d| d.cell == cell_id && d.port == pin.name);
                if !drives {
                    site_net.sinks.push(pin.wire);
                } else if site_net.driver.replace(pin.wire).is_some() {
                    return false;
                }
            }
        }
        let nets: Vec<SiteNet> = nets.into_values().collect();
        route_site(
            &SiteProblem {
                wires: &sites.wires,
                variant,
            },
            &nets,
        )
    }
}

fn route_site(problem: &SiteProblem, nets: &[SiteNet]) -> bool {
    let mut demands = Vec::new();
    let mut exits = Vec::new();
    for (net, pins) in nets.iter().enumerate() {
        for &sink in &pins.sinks {
            let routes = problem.sink_routes(sink, pins.driver);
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
            let forced = pins.users > pins.sinks.len();
            let routes = problem.exit_routes(driver);
            if forced && routes.is_empty() {
                return false;
            }
            demands.push(Demand {
                net,
                kind: DemandKind::Sink,
                routes: vec![Route {
                    wires: vec![driver],
                    via_entry: false,
                }],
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

/// The site-routability rule for a Himbächel xilinx chipdb. Panics for any other uarch.
pub fn site_routing_rule(ctx: &Context) -> ArchValidityCheck {
    let router = SiteRouter::new(ctx);
    Arc::new(move |ctx: &Context, bel: BelId| router.is_valid(ctx, bel))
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

    fn letter_a() -> FxHashMap<Wire, SiteWire> {
        let pip = |class, src, dst| ClassifiedPip {
            class,
            src,
            dst,
            variant: 0,
        };
        let internal = |src, dst| pip(XilinxPipClass::SiteInternal, src, dst);
        site_wires([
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
        ])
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
                &nets
            ),
            routable
        );
    }
}
