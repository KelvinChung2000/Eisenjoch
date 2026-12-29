//! Which BEL outputs reach a BEL input without the tile routing, read from the [`SiteModel`] of
//! each tile type and the dedicated wires between sites.

use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::{FxHashMap, FxHashSet};

use super::site_model::{SiteModel, SiteWire, XilinxPipClass};
use super::site_router::SiteRouter;
use super::{BucketPin, Context};
use crate::chipdb::{BelId, Loc, PipId, WireId};

/// `driver` reaches `user` without the tile routing, when the BEL of `user`
/// is `offset` from the BEL of `driver`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SiteLink {
    pub driver: BucketPin,
    pub user: BucketPin,
    pub offset: Loc,
}

/// The links of a device.
#[derive(Default)]
pub struct SiteLinks {
    links: Vec<SiteLink>,
    captive: BTreeSet<BucketPin>,
}

/// An input pin of a BEL of one tile type, with what reaches it inside its site.
struct SinkPin {
    pin: BucketPin,
    z: i32,
    outputs: Vec<(BucketPin, i32)>,
    inputs: Vec<SiteWire>,
}

fn sink_pins(ctx: &Context, tile: i32, model: &SiteModel) -> Vec<SinkPin> {
    let mut sinks = Vec::new();
    for (index, bel) in model.logic_bels() {
        let z = ctx.chipdb().bel_loc(BelId::new(tile, index)).z;
        for pin in bel.pins.iter().filter(|pin| pin.is_input) {
            let mut wires = model.wiring.wires_reaching(pin.wire, bel.key.variant);
            let outputs = outputs_on(ctx, tile, model, &wires);
            wires.retain(|&wire| model.wiring.is_input_pin(wire));
            sinks.push(SinkPin {
                pin: bucket_pin(ctx, tile, index, pin.name),
                z,
                outputs: outputs.into_iter().map(|(pin, at)| (pin, at.z)).collect(),
                inputs: wires,
            });
        }
    }
    sinks
}

/// How often each offset occurs on the device, by driver and user.
#[derive(Default)]
struct OffsetTally(BTreeMap<(BucketPin, BucketPin), BTreeMap<[i32; 3], usize>>);

impl OffsetTally {
    fn add(&mut self, driver: BucketPin, user: BucketPin, offset: [i32; 3]) {
        let offsets = self.0.entry((driver, user)).or_default();
        *offsets.entry(offset).or_default() += 1;
    }

    /// The offsets of one driver and user follow each other, the most frequent first.
    fn into_links(self) -> Vec<SiteLink> {
        let links = self.0.into_iter().flat_map(|((driver, user), offsets)| {
            let mut offsets: Vec<([i32; 3], usize)> = offsets.into_iter().collect();
            offsets.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
            offsets.into_iter().map(move |([x, y, z], _)| SiteLink {
                driver,
                user,
                offset: Loc::new(x, y, z),
            })
        });
        links.collect()
    }
}

impl SiteLinks {
    pub(super) fn new(ctx: &Context, router: &SiteRouter) -> Self {
        let chipdb = ctx.chipdb();
        let mut sinks_of_type: FxHashMap<i32, Vec<SinkPin>> = FxHashMap::default();
        let mut routed = BTreeSet::new();
        let mut linked = BTreeSet::new();
        let mut tally = OffsetTally::default();
        for tile in 0..chipdb.num_tiles() {
            let Some(model) = router.model(ctx, tile) else {
                continue;
            };
            let sinks = sinks_of_type
                .entry(chipdb.tile_type_index(tile))
                .or_insert_with(|| sink_pins(ctx, tile, model));
            let (x, y) = chipdb.tile_xy(tile);
            for sink in sinks {
                for &(driver, z) in &sink.outputs {
                    linked.insert(sink.pin);
                    tally.add(driver, sink.pin, [0, 0, sink.z - z]);
                }
                for input in &sink.inputs {
                    if routed.contains(&sink.pin) {
                        break;
                    }
                    match dedicated_source(ctx, router, WireId::new(tile, input.0)) {
                        Source::TileRouting => {
                            routed.insert(sink.pin);
                        }
                        Source::Outputs(outputs) => {
                            for (driver, from) in outputs {
                                linked.insert(sink.pin);
                                let offset = [x - from.x, y - from.y, sink.z - from.z];
                                tally.add(driver, sink.pin, offset);
                            }
                        }
                    }
                }
            }
        }
        Self {
            links: tally.into_links(),
            captive: linked.difference(&routed).copied().collect(),
        }
    }

    /// The links from `driver` to `user`, the most frequent offset on the device first.
    pub fn between(
        &self,
        driver: BucketPin,
        user: BucketPin,
    ) -> impl Iterator<Item = &SiteLink> + '_ {
        let links = self.links.iter();
        links.filter(move |link| (link.driver, link.user) == (driver, user))
    }

    /// The links that end at `user`.
    pub fn into_pin(&self, user: BucketPin) -> impl Iterator<Item = &SiteLink> + '_ {
        self.links.iter().filter(move |link| link.user == user)
    }

    /// The pins that no tile routing reaches, such as the `CARRY4` S pins. Their net must come
    /// over a link.
    pub fn captive_pins(&self) -> &BTreeSet<BucketPin> {
        &self.captive
    }
}

fn bucket_pin(ctx: &Context, tile: i32, bel: i32, pin: crate::common::IdString) -> BucketPin {
    BucketPin {
        bucket: ctx.id(ctx.chipdb().bel_type(BelId::new(tile, bel))),
        pin,
    }
}

/// The output pins of `tile` on `wires`.
fn outputs_on(
    ctx: &Context,
    tile: i32,
    model: &SiteModel,
    wires: &[SiteWire],
) -> Vec<(BucketPin, Loc)> {
    let bels = model.logic_bels().flat_map(|(index, bel)| {
        let outputs = bel.pins.iter().filter(|pin| !pin.is_input);
        outputs.map(move |pin| (index, pin))
    });
    bels.filter(|(_, pin)| wires.contains(&pin.wire))
        .map(|(index, pin)| {
            let at = ctx.chipdb().bel_loc(BelId::new(tile, index));
            (bucket_pin(ctx, tile, index, pin.name), at)
        })
        .collect()
}

/// The site wires of each tile type that leave the site over dedicated wires alone.
pub(super) fn dedicated_exits(
    ctx: &Context,
    router: &SiteRouter,
) -> FxHashMap<i32, FxHashSet<SiteWire>> {
    let chipdb = ctx.chipdb();
    let mut exits_of: FxHashMap<i32, FxHashSet<SiteWire>> = FxHashMap::default();
    let mut routed: FxHashSet<(i32, SiteWire)> = FxHashSet::default();
    for tile in 0..chipdb.num_tiles() {
        if router.model(ctx, tile).is_none() {
            continue;
        }
        let tile_type = chipdb.tile_type_index(tile);
        for (index, pip) in (0..).zip(chipdb.tile_type(tile).pips.get()) {
            let source = SiteWire(pip.src_wire);
            let pip = PipId::new(tile, index);
            if XilinxPipClass::of(chipdb, pip) != XilinxPipClass::SiteExit
                || routed.contains(&(tile_type, source))
            {
                continue;
            }
            let exits = exits_of.entry(tile_type).or_default();
            if reaches_tile_routing(ctx, chipdb.pip_dst_wire(pip)) {
                routed.insert((tile_type, source));
                exits.remove(&source);
            } else {
                exits.insert(source);
            }
        }
    }
    exits_of
}

/// Whether a node with more than one source is downhill of `wire`, outside the sites.
fn reaches_tile_routing(ctx: &Context, wire: WireId) -> bool {
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let mut found = vec![chipdb.canonical_wire(wire)];
    let mut next = 0;
    while let Some(&node) = found.get(next) {
        next += 1;
        for arc in graph.downhill_of(node) {
            if XilinxPipClass::of(chipdb, arc.pip) != XilinxPipClass::TileRouting {
                continue;
            }
            let node = chipdb.canonical_wire(chipdb.pip_dst_wire(arc.pip));
            if graph.uphill_of(node).nth(1).is_some() {
                return true;
            }
            if !found.contains(&node) {
                found.push(node);
            }
        }
    }
    false
}

enum Source {
    TileRouting,
    /// The outputs at the other end of a dedicated wire, none where the wire ends unconnected.
    Outputs(Vec<(BucketPin, Loc)>),
}

/// Follow the only way into the site input `wire` back to the site it leaves.
fn dedicated_source(ctx: &Context, router: &SiteRouter, wire: WireId) -> Source {
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let mut node = chipdb.canonical_wire(wire);
    loop {
        let mut arcs = graph.uphill_of(node);
        let Some(arc) = arcs.next() else {
            return Source::Outputs(Vec::new());
        };
        if arcs.next().is_some() {
            return Source::TileRouting;
        }
        let source = chipdb.pip_src_wire(arc.pip);
        if XilinxPipClass::of(chipdb, arc.pip) != XilinxPipClass::SiteExit {
            node = chipdb.canonical_wire(source);
            continue;
        }
        let tile = arc.pip.tile();
        let model = router.model(ctx, tile).expect("a site exit is in a site");
        let wires = model.wiring.wires_reaching(SiteWire(source.index()), 0);
        let passes_routing = wires.iter().any(|&wire| model.wiring.is_input_pin(wire));
        return match passes_routing {
            true => Source::TileRouting,
            false => Source::Outputs(outputs_on(ctx, tile, model, &wires)),
        };
    }
}
