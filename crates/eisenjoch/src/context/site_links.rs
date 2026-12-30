//! Which BEL outputs reach a BEL input without the tile routing, read from the [`SiteModel`] of
//! each tile type and the dedicated wires between sites.

use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::{FxHashMap, FxHashSet};

use super::site_model::{SiteModel, SiteWire, XilinxPipClass};
use super::site_router::SiteRouter;
use super::{BucketPin, Context};
use crate::chipdb::{BelId, Loc, PipId, WireId};
use crate::netlist::PortType;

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

/// Links and routed pins, found tile by tile.
#[derive(Default)]
struct LinkSurvey {
    tally: OffsetTally,
    linked: BTreeSet<BucketPin>,
    routed: BTreeSet<BucketPin>,
}

impl LinkSurvey {
    /// `outputs` reach `sink` inside each tile of its type.
    fn add_inside_tile(&mut self, sink: BucketPin, z: i32, outputs: &[(BucketPin, i32)]) {
        for &(driver, from_z) in outputs {
            self.linked.insert(sink);
            self.tally.add(driver, sink, [0, 0, z - from_z]);
        }
    }

    fn is_routed(&self, sink: BucketPin) -> bool {
        self.routed.contains(&sink)
    }

    /// `source` feeds `sink` on the BEL at `at`.
    fn add_source(&mut self, sink: BucketPin, at: Loc, source: Source) {
        match source {
            Source::TileRouting => {
                self.routed.insert(sink);
            }
            Source::Outputs(outputs) => {
                for (driver, from) in outputs {
                    self.linked.insert(sink);
                    let offset = [at.x - from.x, at.y - from.y, at.z - from.z];
                    self.tally.add(driver, sink, offset);
                }
            }
        }
    }

    fn into_links(self) -> SiteLinks {
        SiteLinks {
            links: self.tally.into_links(),
            captive: self.linked.difference(&self.routed).copied().collect(),
        }
    }
}

impl SiteLinks {
    pub(super) fn new(ctx: &Context, router: &SiteRouter) -> Self {
        let chipdb = ctx.chipdb();
        let mut sinks_of_type: FxHashMap<i32, Vec<SinkPin>> = FxHashMap::default();
        let mut survey = LinkSurvey::default();
        for tile in 0..chipdb.num_tiles() {
            let Some(model) = router.model(ctx, tile) else {
                continue;
            };
            let sinks = sinks_of_type
                .entry(chipdb.tile_type_index(tile))
                .or_insert_with(|| sink_pins(ctx, tile, model));
            let (x, y) = chipdb.tile_xy(tile);
            for sink in sinks {
                survey.add_inside_tile(sink.pin, sink.z, &sink.outputs);
                for input in &sink.inputs {
                    if survey.is_routed(sink.pin) {
                        break;
                    }
                    let source = dedicated_source(ctx, router, WireId::new(tile, input.0));
                    survey.add_source(sink.pin, Loc::new(x, y, sink.z), source);
                }
            }
        }
        survey.into_links()
    }

    /// The links of a chipdb without site pips, where a tile takes the place of a site. An output
    /// reaches an input inside a tile over a wire that both join or through one pip. Pins that
    /// reach each other from several relative slots get no link, because the placer can choose.
    pub fn of_tiles(ctx: &Context) -> Self {
        let chipdb = ctx.chipdb();
        let mut sinks_of_type: FxHashMap<i32, Vec<TileSink>> = FxHashMap::default();
        let outputs = output_wires(ctx);
        let mut survey = LinkSurvey::default();
        for tile in 0..chipdb.num_tiles() {
            let sinks = sinks_of_type
                .entry(chipdb.tile_type_index(tile))
                .or_insert_with(|| tile_sinks(ctx, tile));
            let (x, y) = chipdb.tile_xy(tile);
            for sink in sinks {
                survey.add_inside_tile(sink.pin, sink.z, &sink.outputs);
                if !survey.is_routed(sink.pin) {
                    let source = tile_source(ctx, &outputs, WireId::new(tile, sink.wire));
                    survey.add_source(sink.pin, Loc::new(x, y, sink.z), source);
                }
            }
        }
        let mut links = survey.into_links();
        links.keep_single_slots();
        links
    }

    fn keep_single_slots(&mut self) {
        let mut slots: BTreeMap<(BucketPin, BucketPin), usize> = BTreeMap::new();
        for link in &self.links {
            *slots.entry((link.driver, link.user)).or_default() += 1;
        }
        let is_single = |link: &SiteLink| slots[&(link.driver, link.user)] == 1;
        self.links.retain(is_single);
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

/// The site pins of each tile type that dedicated wires alone join to the tile.
pub(super) fn dedicated_pins(
    ctx: &Context,
    router: &SiteRouter,
) -> FxHashMap<i32, FxHashSet<SiteWire>> {
    let chipdb = ctx.chipdb();
    let mut pins_of: FxHashMap<i32, FxHashSet<SiteWire>> = FxHashMap::default();
    let mut routed: FxHashSet<(i32, SiteWire)> = FxHashSet::default();
    for tile in 0..chipdb.num_tiles() {
        if router.model(ctx, tile).is_none() {
            continue;
        }
        let tile_type = chipdb.tile_type_index(tile);
        for (index, data) in (0..).zip(chipdb.tile_type(tile).pips.get()) {
            let pip = PipId::new(tile, index);
            let class = XilinxPipClass::of(chipdb, pip);
            let pin = match class {
                XilinxPipClass::SiteExit => SiteWire(data.src_wire),
                XilinxPipClass::SiteEntry => SiteWire(data.dst_wire),
                _ => continue,
            };
            if routed.contains(&(tile_type, pin)) {
                continue;
            }
            let is_routed = if class == XilinxPipClass::SiteExit {
                reaches_tile_routing(ctx, chipdb.pip_dst_wire(pip))
            } else {
                let source = dedicated_source(ctx, router, WireId::new(tile, pin.0));
                matches!(source, Source::TileRouting)
            };
            let pins = pins_of.entry(tile_type).or_default();
            if is_routed {
                routed.insert((tile_type, pin));
                pins.remove(&pin);
            } else {
                pins.insert(pin);
            }
        }
    }
    pins_of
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

/// A pin of a BEL of one tile type.
struct TilePin {
    bel: i32,
    pin: BucketPin,
    z: i32,
    wire: i32,
    is_input: bool,
}

/// An input pin of a BEL of one tile type, with the outputs of other BELs that reach it there.
struct TileSink {
    pin: BucketPin,
    z: i32,
    wire: i32,
    outputs: Vec<(BucketPin, i32)>,
}

fn tile_pins(ctx: &Context, tile: i32) -> Vec<TilePin> {
    let chipdb = ctx.chipdb();
    let bels = (0..).zip(chipdb.tile_type(tile).bels.get());
    bels.flat_map(|(index, bel)| {
        let z = chipdb.bel_loc(BelId::new(tile, index)).z;
        bel.pins.get().iter().map(move |pin| {
            let name = chipdb.constid_str(pin.name());
            let name = name.expect("a BEL pin name has a constid string");
            TilePin {
                bel: index,
                pin: bucket_pin(ctx, tile, index, ctx.id(name)),
                z,
                wire: pin.wire(),
                is_input: pin.dir() == PortType::In as i32,
            }
        })
    })
    .collect()
}

fn tile_sinks(ctx: &Context, tile: i32) -> Vec<TileSink> {
    let (sinks, outputs): (Vec<_>, Vec<_>) = tile_pins(ctx, tile)
        .into_iter()
        .partition(|pin| pin.is_input);
    let mut feeds: FxHashMap<i32, BTreeSet<i32>> = FxHashMap::default();
    for sink in &sinks {
        feeds.entry(sink.wire).or_default().insert(sink.wire);
    }
    for pip in ctx.chipdb().tile_type(tile).pips.get() {
        if let Some(sources) = feeds.get_mut(&{ pip.dst_wire }) {
            sources.insert(pip.src_wire);
        }
    }
    let sinks = sinks.into_iter().map(|sink| {
        let sources = &feeds[&sink.wire];
        let reaching = outputs
            .iter()
            .filter(|output| output.bel != sink.bel && sources.contains(&output.wire));
        TileSink {
            outputs: reaching.map(|output| (output.pin, output.z)).collect(),
            pin: sink.pin,
            z: sink.z,
            wire: sink.wire,
        }
    });
    sinks.collect()
}

/// The BEL outputs of the device, by the node they drive.
type OutputWires = FxHashMap<WireId, Vec<(BucketPin, Loc)>>;

fn output_wires(ctx: &Context) -> OutputWires {
    let chipdb = ctx.chipdb();
    let mut pins_of_type: FxHashMap<i32, Vec<TilePin>> = FxHashMap::default();
    let mut outputs = OutputWires::default();
    for tile in 0..chipdb.num_tiles() {
        let pins = pins_of_type
            .entry(chipdb.tile_type_index(tile))
            .or_insert_with(|| tile_pins(ctx, tile));
        let (x, y) = chipdb.tile_xy(tile);
        for output in pins.iter().filter(|pin| !pin.is_input) {
            let node = chipdb.canonical_wire(WireId::new(tile, output.wire));
            let at = outputs.entry(node).or_default();
            at.push((output.pin, Loc::new(x, y, output.z)));
        }
    }
    outputs
}

/// The outputs that feed the BEL input `wire`, unless a wire with several sources is on a way in.
fn tile_source(ctx: &Context, outputs: &OutputWires, wire: WireId) -> Source {
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let input = chipdb.canonical_wire(wire);
    let mut found = outputs.get(&input).cloned().unwrap_or_default();
    let mut seen = FxHashSet::from_iter([input]);
    for arc in graph.uphill_of(input) {
        let mut node = chipdb.canonical_wire(chipdb.pip_src_wire(arc.pip));
        while seen.insert(node) {
            if let Some(drivers) = outputs.get(&node) {
                found.extend(drivers);
                break;
            }
            let mut arcs = graph.uphill_of(node);
            let Some(arc) = arcs.next() else {
                break;
            };
            if arcs.next().is_some() {
                return Source::TileRouting;
            }
            node = chipdb.canonical_wire(chipdb.pip_src_wire(arc.pip));
        }
    }
    Source::Outputs(found)
}
