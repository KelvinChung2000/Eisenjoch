//! The inside of the sites of one tile type, read from the site pips of the chipdb. A site holds
//! logic BELs, which cells occupy, and routing BELs, which only pass a net on.

use rustc_hash::{FxHashMap, FxHashSet};

use super::xc7_lut::{LutBel, LutPin, LUT_CELL_TYPE};
use super::Context;
use crate::chipdb::{BelDataPod, ChipDb, PipDataPod, PipId, RelPtr, SiteKey};
use crate::common::IdString;
use crate::netlist::PortType;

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
    pub(super) fn of(chipdb: &ChipDb, pip: PipId) -> Self {
        Self::from_flags(chipdb.pip_info(pip).flags)
    }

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
    bel_name: i32,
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
pub(super) enum PipRule {
    Always,
    InVariant(SiteKey),
    Permutes(SiteWire),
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
                Self::Permutes(SiteWire(pip.dst_wire))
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

/// A wire inside a site, by its index in the tile type.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct SiteWire(pub i32);

/// A routing BEL, by its index in the [`SiteModel`] of its tile type.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub(super) struct RoutingBelId(u32);

/// A site multiplexer or switch, such as `AOUTMUX` or `ACY0` of an xc7 slice. It passes one of
/// its inputs to its output, so it serves one net, and no cell occupies it.
#[derive(Debug)]
pub struct RoutingBel {
    pub name: IdString,
    pub output: SiteWire,
    pub inputs: Vec<RoutingInput>,
}

/// One input of a routing BEL, usable while the site is in `variant` or, for 0, always.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RoutingInput {
    pub wire: SiteWire,
    pub variant: u8,
}

impl RoutingInput {
    fn usable_in(self, variant: u8) -> bool {
        self.variant == 0 || self.variant == variant
    }
}

/// How a net leaves a site.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Exit {
    Routed,
    /// Over a dedicated wire, which reaches only captive pins of other sites.
    Dedicated,
}

/// What joins one site wire to the rest of the site and to the tile.
#[derive(Default)]
struct WireLinks {
    drivers: Vec<RoutingBelId>,
    readers: Vec<RoutingBelId>,
    is_input_pin: bool,
    is_output_pin: bool,
}

pub(super) struct SitePip {
    pub class: XilinxPipClass,
    pub src: SiteWire,
    pub dst: SiteWire,
    pub variant: u8,
    /// The routing BEL of a [`XilinxPipClass::SiteInternal`] pip.
    pub bel: IdString,
}

/// The routing BELs and site pins of a tile type, linked by its site wires.
#[derive(Default)]
pub(super) struct SiteWiring {
    wires: FxHashMap<SiteWire, WireLinks>,
    routing_bels: Vec<RoutingBel>,
    /// The `const_value` of the wires that the silicon ties to a constant.
    constants: FxHashMap<SiteWire, i32>,
    dedicated_pins: FxHashSet<SiteWire>,
}

impl SiteWiring {
    pub(super) fn new(pips: impl IntoIterator<Item = SitePip>) -> Self {
        let mut wiring = Self::default();
        for pip in pips {
            match pip.class {
                XilinxPipClass::SiteEntry | XilinxPipClass::LutPermutation => {
                    wiring.links_mut(pip.dst).is_input_pin = true;
                }
                XilinxPipClass::SiteExit => wiring.links_mut(pip.src).is_output_pin = true,
                XilinxPipClass::SiteInternal => wiring.add_routing_input(&pip),
                XilinxPipClass::TileRouting
                | XilinxPipClass::LutRoutethru
                | XilinxPipClass::ConstDriver
                | XilinxPipClass::Unroutable => {}
            }
        }
        wiring
    }

    fn links_mut(&mut self, wire: SiteWire) -> &mut WireLinks {
        self.wires.entry(wire).or_default()
    }

    fn add_routing_input(&mut self, pip: &SitePip) {
        let id = self.routing_bel_onto(pip.dst, pip.bel);
        let input = RoutingInput {
            wire: pip.src,
            variant: pip.variant,
        };
        let inputs = &mut self.routing_bels[id.0 as usize].inputs;
        if !inputs.contains(&input) {
            inputs.push(input);
        }
        let readers = &mut self.links_mut(pip.src).readers;
        if !readers.contains(&id) {
            readers.push(id);
        }
    }

    /// The routing BEL `name` that drives `output`, added when it is new.
    fn routing_bel_onto(&mut self, output: SiteWire, name: IdString) -> RoutingBelId {
        let known = self.wires.get(&output).and_then(|links| {
            let mut drivers = links.drivers.iter();
            drivers.find(|&&id| self.routing_bels[id.0 as usize].name == name)
        });
        if let Some(&id) = known {
            return id;
        }
        let id = RoutingBelId(self.routing_bels.len() as u32);
        self.routing_bels.push(RoutingBel {
            name,
            output,
            inputs: Vec::new(),
        });
        self.links_mut(output).drivers.push(id);
        id
    }

    pub(super) fn with_constants(self, constants: FxHashMap<SiteWire, i32>) -> Self {
        Self { constants, ..self }
    }

    /// Set the site pins that only dedicated wires join to the tile, such as `COUT` and `CIN`.
    pub(super) fn set_dedicated_pins(&mut self, pins: FxHashSet<SiteWire>) {
        self.dedicated_pins = pins;
    }

    pub(super) fn is_exit(&self, wire: SiteWire, exit: Exit) -> bool {
        let is_dedicated = self.dedicated_pins.contains(&wire);
        self.wires[&wire].is_output_pin && is_dedicated == (exit == Exit::Dedicated)
    }

    /// The `const_value` that the silicon ties `wire` to.
    pub(super) fn constant(&self, wire: SiteWire) -> Option<i32> {
        self.constants.get(&wire).copied()
    }

    pub(super) fn contains(&self, wire: SiteWire) -> bool {
        self.wires.contains_key(&wire)
    }

    pub(super) fn is_input_pin(&self, wire: SiteWire) -> bool {
        self.wires[&wire].is_input_pin
    }

    /// The wires that a routing BEL can pass to `wire` in `variant`.
    pub(super) fn sources(&self, wire: SiteWire, variant: u8) -> Vec<SiteWire> {
        let drivers = self.wires[&wire].drivers.iter();
        drivers
            .flat_map(|&id| &self.routing_bels[id.0 as usize].inputs)
            .filter(|input| input.usable_in(variant))
            .map(|input| input.wire)
            .collect()
    }

    /// `wire` and every wire that routing BELs can bring to it in `variant`.
    pub(super) fn wires_reaching(&self, wire: SiteWire, variant: u8) -> Vec<SiteWire> {
        let mut found = vec![wire];
        let mut next = 0;
        while let Some(&wire) = found.get(next) {
            for source in self.sources(wire, variant) {
                if !found.contains(&source) {
                    found.push(source);
                }
            }
            next += 1;
        }
        found
    }

    /// The input pins of the site that can bring a net to `wire` in `variant`. A dedicated one
    /// counts only where no other input reaches `wire`, because a routed net cannot enter there.
    pub(super) fn inputs_reaching(&self, wire: SiteWire, variant: u8) -> Vec<SiteWire> {
        let mut wires = self.wires_reaching(wire, variant);
        wires.retain(|&wire| self.is_input_pin(wire));
        let is_routed = |wire: &SiteWire| !self.dedicated_pins.contains(wire);
        if wires.iter().any(is_routed) {
            wires.retain(is_routed);
        }
        wires
    }

    /// The wires that a routing BEL can pass `wire` to in `variant`.
    pub(super) fn targets(&self, wire: SiteWire, variant: u8) -> Vec<SiteWire> {
        let readers = self.wires[&wire].readers.iter();
        readers
            .map(|&id| &self.routing_bels[id.0 as usize])
            .filter(|bel| {
                let mut inputs = bel.inputs.iter();
                inputs.any(|input| input.wire == wire && input.usable_in(variant))
            })
            .map(|bel| bel.output)
            .collect()
    }
}

/// A pin of a logic BEL on a site wire.
pub(super) struct LogicPin {
    pub name: IdString,
    pub wire: SiteWire,
    pub is_input: bool,
}

/// A logic BEL with at least one pin on a site wire.
pub(super) struct LogicBel {
    pub key: SiteKey,
    /// LUT inputs are left out: any net can enter there, and the LUT pair rule decides.
    pub pins: Box<[LogicPin]>,
}

/// The sites of one tile type.
pub struct SiteModel {
    pub(super) wiring: SiteWiring,
    /// By BEL index in the tile type.
    logic_bels: Box<[Option<LogicBel>]>,
    bels_of_site: FxHashMap<u16, Vec<i32>>,
    /// By pip index in the tile type, or empty when every pip is always available.
    pip_rules: Box<[PipRule]>,
    /// The LUT BELs with a write address on each wire, or a read address beside one.
    memory_addresses: FxHashMap<SiteWire, Vec<i32>>,
}

impl SiteModel {
    /// `None` for a tile type without sites or pip rules.
    pub(super) fn new(ctx: &Context, tile_type: i32) -> Option<Self> {
        let chipdb = ctx.chipdb();
        let tile_type = chipdb.tile_type_by_index(tile_type);
        let name = |constid: i32| {
            chipdb
                .constid_str(constid)
                .expect("a chipdb pin or routing BEL name has a constid string")
        };
        let pips = tile_type.pips.get();
        let luts = LutSlots::new(chipdb, tile_type.bels.get());
        let mut pip_rules: Vec<PipRule> = pips.iter().map(|pip| PipRule::new(pip, &luts)).collect();
        let wiring = SiteWiring::new(pips.iter().zip(&pip_rules).map(|(pip, rule)| {
            let class = XilinxPipClass::from_flags(pip.flags);
            SitePip {
                class,
                src: SiteWire(pip.src_wire),
                dst: SiteWire(pip.dst_wire),
                variant: rule.variant(),
                bel: match class {
                    XilinxPipClass::SiteInternal => {
                        ctx.id(name(pip_extra_data(&pip.extra_data).bel_name))
                    }
                    _ => IdString::EMPTY,
                },
            }
        }));
        let memory_addresses = memory_addresses(chipdb, tile_type.bels.get());
        for rule in &mut pip_rules {
            if matches!(rule, PipRule::Permutes(wire) if !memory_addresses.contains_key(wire)) {
                *rule = PipRule::Always;
            }
        }
        let wires = tile_type.wires.get().iter().zip(0..);
        let tied = wires.filter(|(wire, _)| wire.const_value != 0);
        let constants = tied.map(|(wire, index)| (SiteWire(index), wire.const_value));
        let wiring = wiring.with_constants(constants.collect());
        if pip_rules.iter().all(|&rule| rule == PipRule::Always) {
            pip_rules.clear();
        }
        if wiring.wires.is_empty() && pip_rules.is_empty() {
            return None;
        }
        let logic_bels: Box<[Option<LogicBel>]> = tile_type
            .bels
            .get()
            .iter()
            .map(|bel| {
                let key = SiteKey::unpack(bel.site)?;
                let is_lut = chipdb.constid_str(bel.bel_type()) == Some(LUT_CELL_TYPE);
                let pins: Box<[LogicPin]> = bel
                    .pins
                    .get()
                    .iter()
                    .filter(|pin| wiring.contains(SiteWire(pin.wire())))
                    .filter(|pin| !is_lut || LutPin::of(name(pin.name())) != LutPin::Input)
                    .map(|pin| LogicPin {
                        name: ctx.id(name(pin.name())),
                        wire: SiteWire(pin.wire()),
                        is_input: pin.dir() == PortType::In as i32,
                    })
                    .collect();
                (!pins.is_empty()).then_some(LogicBel { key, pins })
            })
            .collect();
        let mut bels_of_site: FxHashMap<u16, Vec<i32>> = FxHashMap::default();
        for (index, bel) in logic_bels.iter().enumerate() {
            if let Some(bel) = bel {
                let bels = bels_of_site.entry(bel.key.site).or_default();
                bels.push(index as i32);
            }
        }
        Some(Self {
            wiring,
            logic_bels,
            bels_of_site,
            pip_rules: pip_rules.into_boxed_slice(),
            memory_addresses,
        })
    }

    pub fn routing_bels(&self) -> &[RoutingBel] {
        &self.wiring.routing_bels
    }

    /// `None` for a BEL without a pin on a site wire.
    pub(super) fn logic_bel(&self, index: i32) -> Option<&LogicBel> {
        self.logic_bels[index as usize].as_ref()
    }

    /// Every BEL with a pin on a site wire, with its index in the tile type, in index order.
    pub(super) fn logic_bels(&self) -> impl Iterator<Item = (i32, &LogicBel)> {
        let bels = (0..).zip(&self.logic_bels);
        bels.filter_map(|(index, bel)| Some((index, bel.as_ref()?)))
    }

    /// The logic BELs of `site` with their index in the tile type.
    pub(super) fn logic_bels_of(&self, site: u16) -> impl Iterator<Item = (i32, &LogicBel)> {
        let indices = self.bels_of_site.get(&site).into_iter().flatten();
        indices.map(|&index| {
            let bel = self.logic_bel(index);
            (index, bel.expect("bels_of_site lists only site BELs"))
        })
    }

    pub(super) fn pip_rule(&self, index: i32) -> PipRule {
        let rule = self.pip_rules.get(index as usize);
        rule.copied().unwrap_or(PipRule::Always)
    }

    /// The LUT BELs that a [`PipRule::Permutes`] pip onto `wire` gives an address.
    pub(super) fn memories_addressed_by(&self, wire: SiteWire) -> &[i32] {
        &self.memory_addresses[&wire]
    }
}

fn memory_addresses(chipdb: &ChipDb, bels: &[BelDataPod]) -> FxHashMap<SiteWire, Vec<i32>> {
    let name = |constid: i32| chipdb.constid_str(constid).unwrap_or_default();
    let mut addresses: FxHashMap<SiteWire, Vec<i32>> = FxHashMap::default();
    for (index, bel) in bels
        .iter()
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
            let wire = SiteWire(pin.wire());
            addresses.entry(wire).or_default().push(index as i32);
        }
    }
    addresses
}
