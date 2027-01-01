//! The LUTs, the logic cells, the sites and the LUT slots of the loaded device: what its device section says, and
//! what follows from that by the wiring and the cell timing of the chip database.

use rustc_hash::{FxHashMap, FxHashSet};

use super::luts::{LutPorts, LutRole};
use super::Context;
use crate::chipdb::device_section::{self, Contexts, LogicCell};
use crate::chipdb::{
    BelDataPod, BelId, ChipDb, Direction, PackageError, PipDataPod, PipId, WireId,
};
use crate::common::{IdString, IdStringPool};
use crate::netlist::{CellId, PortType};

/// A wire of a tile type.
pub(crate) type Wire = i32;

/// The site of a BEL or PIP in its tile, and the variant of the site that has it.
/// Every variant has what variant 0 has.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct SitePlace {
    pub site: u16,
    pub variant: u8,
}

/// A PIP that feeds input `to` of the LUTs in `slot` from the wire of input `from`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct LutPermutationPip {
    pub slot: u16,
    pub from: u8,
    pub to: u8,
}

impl LutPermutationPip {
    pub(crate) fn is_identity(self) -> bool {
        self.from == self.to
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum PipClass {
    #[default]
    Routing,
    SiteEntry,
    SiteExit,
    SiteInternal(SitePlace),
    LutPermutation(LutPermutationPip),
    /// It passes a net through the LUTs of this slot.
    LutThrough(u16),
    Blocked,
}

/// A PIP inside a site, seen from one of its ends.
#[derive(Clone, Copy)]
pub(crate) struct SiteArc {
    pub wire: Wire,
    pub variant: u8,
}

#[derive(Default)]
pub(crate) struct SiteWire {
    pub uphill: Vec<SiteArc>,
    pub downhill: Vec<SiteArc>,
    pub entry: bool,
    pub exit: bool,
}

/// The wires that the PIPs of the sites of one tile type touch.
#[derive(Default)]
pub(crate) struct SiteWires(FxHashMap<Wire, SiteWire>);

impl SiteWires {
    pub(crate) fn add(&mut self, class: PipClass, [src, dst]: [Wire; 2]) {
        match class {
            PipClass::SiteEntry | PipClass::LutPermutation(_) => self.wire(dst).entry = true,
            PipClass::SiteExit => self.wire(src).exit = true,
            PipClass::SiteInternal(SitePlace { variant, .. }) => {
                let arc = |wire| SiteArc { wire, variant };
                self.wire(dst).uphill.push(arc(src));
                self.wire(src).downhill.push(arc(dst));
            }
            PipClass::Routing | PipClass::LutThrough(_) | PipClass::Blocked => {}
        }
    }

    fn wire(&mut self, wire: Wire) -> &mut SiteWire {
        self.0.entry(wire).or_default()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn get(&self, wire: Wire) -> Option<&SiteWire> {
        self.0.get(&wire)
    }

    /// The wires on which nets enter and leave the sites, each with the way out of its site.
    pub(crate) fn ends(&self) -> impl Iterator<Item = (Wire, Direction)> + '_ {
        self.0.iter().flat_map(|(&wire, data)| {
            let entry = data.entry.then_some((wire, Direction::Uphill));
            let exit = data.exit.then_some((wire, Direction::Downhill));
            entry.into_iter().chain(exit)
        })
    }

    pub(crate) fn entries_to(&self, wire: Wire) -> impl Iterator<Item = Wire> + '_ {
        let reached = self.reached(wire, |data| &data.uphill).into_iter();
        reached.filter(|wire| self.0[wire].entry)
    }

    pub(crate) fn exits_of(&self, wire: Wire) -> impl Iterator<Item = Wire> + '_ {
        let reached = self.reached(wire, |data| &data.downhill).into_iter();
        reached.filter(|wire| self.0[wire].exit)
    }

    /// The wires that `start` reaches over the arcs that `next` lists, `start` included.
    fn reached(&self, start: Wire, next: impl Fn(&SiteWire) -> &[SiteArc]) -> FxHashSet<Wire> {
        let mut reached: FxHashSet<i32> = FxHashSet::from_iter([start]);
        let mut frontier = vec![start];
        while let Some(wire) = frontier.pop() {
            let arcs = self.get(wire).map_or(&[][..], &next);
            frontier.extend(
                arcs.iter()
                    .map(|arc| arc.wire)
                    .filter(|&w| reached.insert(w)),
            );
        }
        reached
    }
}

/// The half of a fractured LUT that a BEL is. The narrow half has one input fewer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LutHalf {
    Wide,
    Narrow,
}

pub(crate) struct LutPair {
    pub half: LutHalf,
    pub partner: i32,
    /// The registers inside the site that only the narrow half reaches.
    pub own_registers: Box<[i32]>,
}

pub(crate) struct LutBel {
    /// Its place in [`Device::luts`].
    lut_type: usize,
    pub takes_memory: bool,
    pub pair: Option<LutPair>,
}

impl LutBel {
    pub(crate) fn is_narrow(&self) -> bool {
        matches!(&self.pair, Some(pair) if pair.half == LutHalf::Narrow)
    }
}

#[derive(Default)]
pub(crate) struct DeviceBel {
    pub place: Option<SitePlace>,
    pub lut: Option<LutBel>,
}

/// The LUT BELs whose table inputs one group of input wires feeds.
pub(crate) struct LutSlot {
    pub cell_type: IdString,
    pub bels: Box<[i32]>,
}

pub(crate) struct DeviceTile {
    pub bels: Box<[DeviceBel]>,
    pub site_wires: SiteWires,
    pub slots: Box<[LutSlot]>,
    /// Empty when every PIP is [`PipClass::Routing`].
    pips: Box<[PipClass]>,
}

impl DeviceTile {
    pub(crate) fn pip_class(&self, pip: i32) -> PipClass {
        self.pips.get(pip as usize).copied().unwrap_or_default()
    }

    /// The two halves of each fractured LUT as `[wide, narrow]`.
    pub(crate) fn lut_pairs(&self) -> impl Iterator<Item = [i32; 2]> + '_ {
        (0..).zip(&self.bels).filter_map(|(index, bel)| {
            let pair = bel.lut.as_ref()?.pair.as_ref()?;
            (pair.half == LutHalf::Narrow).then_some([pair.partner, index])
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Constant {
    Gnd,
    Vcc,
}

impl Constant {
    /// The names that generators give the value of a wire.
    fn of_value(name: &str) -> Option<Self> {
        match name {
            "GND" | "0" => Some(Self::Gnd),
            "VCC" | "1" => Some(Self::Vcc),
            _ => None,
        }
    }
}

/// The BELs whose only pin drives a wire of a constant value that leads out of any site.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct ConstantDriver {
    pub value: Constant,
    pub bel_type: IdString,
    pub pin: IdString,
}

/// A register type whose BELs are all in sites.
pub(crate) struct SiteRegister {
    pub bel_type: IdString,
    /// The site inputs that feed the data pins without a LUT, for each BEL.
    pub inputs_per_bel: f64,
}

pub(crate) struct Device {
    luts: Box<[LutPorts]>,
    registers: FxHashSet<IdString>,
    site_registers: Box<[SiteRegister]>,
    constant_drivers: Box<[ConstantDriver]>,
    port_buffer: Option<IdString>,
    clock_buffers: Box<[IdString]>,
    sparse_switches: bool,
    tile_types: Box<[DeviceTile]>,
}

impl Device {
    pub(crate) fn new(chipdb: &ChipDb, id_pool: &IdStringPool) -> Self {
        let section = chipdb.device();
        let luts: Box<[LutPorts]> = section
            .into_iter()
            .flat_map(|section| &section.luts)
            .map(|lut| LutPorts::new(id_pool, lut))
            .collect();
        let registers = register_types(chipdb);
        let names = Names { chipdb, id_pool };
        let facts: FxHashMap<u32, &device_section::TileType> = section
            .into_iter()
            .flat_map(|section| &section.tile_types)
            .map(|tile_type| (tile_type.chip_type, tile_type))
            .collect();
        let tile_types: Box<[DeviceTile]> = (0..chipdb.num_tile_types() as u32)
            .map(|index| {
                TileReader {
                    names,
                    chip_bels: chipdb.bels_of_type(index as i32),
                    chip_pips: chipdb.pips_of_type(index as i32),
                    luts: &luts,
                    registers: &registers,
                }
                .read(facts.get(&index).copied())
            })
            .collect();
        let site_registers = registers
            .iter()
            .filter_map(|&bel_type| site_register(chipdb, &tile_types, bel_type))
            .collect();
        Self {
            luts,
            registers,
            site_registers,
            constant_drivers: constant_drivers(names, &tile_types),
            port_buffer: port_buffer(names),
            clock_buffers: section
                .into_iter()
                .flat_map(|section| &section.clock_buffers)
                .map(|bel_type| id_pool.intern(bel_type))
                .collect(),
            sparse_switches: section.is_some_and(|section| section.sparse_switches),
            tile_types,
        }
    }

    pub(crate) fn luts(&self) -> &[LutPorts] {
        &self.luts
    }

    /// The LUT ports of a cell of `cell_type`, or `None` for another cell.
    #[inline]
    pub(crate) fn lut(&self, cell_type: IdString) -> Option<&LutPorts> {
        self.luts.iter().find(|lut| lut.cell_type() == cell_type)
    }

    pub(crate) fn ports_of(&self, bel: &LutBel) -> &LutPorts {
        &self.luts[bel.lut_type]
    }

    /// Whether a BEL of this type holds one bit of state and has one output.
    pub(crate) fn is_register(&self, bel_type: IdString) -> bool {
        self.registers.contains(&bel_type)
    }

    pub(crate) fn site_registers(&self) -> &[SiteRegister] {
        &self.site_registers
    }

    /// The first type of BEL that drives `value`.
    pub(crate) fn constant_driver(&self, value: Constant) -> Option<ConstantDriver> {
        let mut drivers = self.constant_drivers.iter().copied();
        drivers.find(|driver| driver.value == value)
    }

    /// The constant that a cell of `cell_type` drives.
    pub(crate) fn constant(&self, cell_type: IdString) -> Option<Constant> {
        let mut drivers = self.constant_drivers.iter();
        let driver = drivers.find(|driver| driver.bel_type == cell_type)?;
        Some(driver.value)
    }

    /// The type of BEL that is the buffer and the pad of a top-level port in one.
    pub(crate) fn port_buffer(&self) -> Option<IdString> {
        self.port_buffer
    }

    pub(crate) fn clock_buffers(&self) -> &[IdString] {
        &self.clock_buffers
    }

    /// Whether a place is legal only if a path of each net leads to its BEL pins.
    pub(crate) fn has_sparse_switches(&self) -> bool {
        self.sparse_switches
    }

    pub(crate) fn has_sites(&self) -> bool {
        self.tile_types
            .iter()
            .any(|tile| !tile.site_wires.is_empty())
    }

    pub(crate) fn has_lut_slots(&self) -> bool {
        self.tile_types.iter().any(|tile| !tile.slots.is_empty())
    }

    #[inline]
    pub(crate) fn tile_type(&self, index: i32) -> &DeviceTile {
        &self.tile_types[index as usize]
    }

    #[inline]
    pub(crate) fn tile(&self, chipdb: &ChipDb, tile: i32) -> &DeviceTile {
        self.tile_type(chipdb.tile_type_index(tile))
    }

    /// The LUT that `bel` holds a cell of.
    #[inline]
    pub(crate) fn lut_bel(&self, chipdb: &ChipDb, bel: BelId) -> Option<&LutBel> {
        self.tile(chipdb, bel.tile()).bels[bel.index() as usize]
            .lut
            .as_ref()
    }

    pub(crate) fn permutation(&self, chipdb: &ChipDb, pip: PipId) -> Option<LutPermutationPip> {
        match self.tile(chipdb, pip.tile()).pip_class(pip.index()) {
            PipClass::LutPermutation(permutation) => Some(permutation),
            _ => None,
        }
    }

    /// Whether the pair fixup still chooses the pin of `port`, an input of a cell of `cell_type`.
    pub(crate) fn is_logical_input(&self, cell_type: IdString, port: IdString) -> bool {
        self.lut(cell_type)
            .is_some_and(|lut| lut.role(port) == LutRole::LogicalInput)
    }

    /// Whether `cell` is a LUT that works as a memory or a shift register.
    pub(crate) fn uses_write_port(&self, ctx: &Context, cell: CellId) -> bool {
        let data = ctx.design.cell(cell);
        self.lut(data.cell_type)
            .is_some_and(|lut| lut.modes(data) != 0)
    }

    /// The port of `cell` that BEL pin `pin` carries: the lower output of a LUT on a narrow half
    /// carries its logical output.
    pub(crate) fn pin_port(&self, ctx: &Context, cell: CellId, pin: IdString) -> IdString {
        let data = ctx.design.cell(cell);
        self.lut(data.cell_type)
            .map_or(pin, |lut| lut.pin_port(data, pin))
    }
}

#[derive(Clone, Copy)]
struct Names<'a> {
    chipdb: &'a ChipDb,
    id_pool: &'a IdStringPool,
}

impl Names<'_> {
    fn id(self, constid: i32) -> IdString {
        let name = self.chipdb.constid_str(constid);
        self.id_pool
            .intern(name.expect("a BEL type or pin has a name"))
    }
}

/// The BEL types with a clocked timing arc and one output on every BEL.
fn register_types(chipdb: &ChipDb) -> FxHashSet<IdString> {
    let Some(speed_grade) = chipdb.speed_grade(0) else {
        return FxHashSet::default();
    };
    let clocked = speed_grade.cell_types.get().iter().filter(|cell| {
        let mut pins = cell.pins.get().iter();
        pins.any(|pin| !pin.reg_arcs.is_empty())
    });
    let mut registers: FxHashSet<i32> = clocked.map(|cell| cell.type_variant).collect();
    let mut present: FxHashSet<i32> = FxHashSet::default();
    for tile_type in 0..chipdb.num_tile_types() as i32 {
        for bel in chipdb.bels_of_type(tile_type) {
            let outputs = bel.pins.get().iter().filter(|pin| is_output(pin.dir()));
            present.insert(bel.bel_type());
            if outputs.count() != 1 {
                registers.remove(&bel.bel_type());
            }
        }
    }
    let placeable = registers.intersection(&present);
    placeable.map(|&bel_type| IdString(bel_type)).collect()
}

fn constant_drivers(names: Names<'_>, tiles: &[DeviceTile]) -> Box<[ConstantDriver]> {
    let chipdb = names.chipdb;
    let mut drivers = Vec::new();
    for (tile_type, tile) in (0..).zip(tiles) {
        let constants: Vec<i32> = chipdb.wire_constants_of_type(tile_type).collect();
        for bel in chipdb.bels_of_type(tile_type) {
            let [pin] = bel.pins.get() else {
                continue;
            };
            if tile.site_wires.get(pin.wire()).is_some() {
                continue;
            }
            let value = chipdb.constid_str(constants[pin.wire() as usize]);
            let value = value.and_then(Constant::of_value);
            if let Some(value) = value.filter(|_| is_output(pin.dir())) {
                let driver = ConstantDriver {
                    value,
                    bel_type: names.id(bel.bel_type()),
                    pin: names.id(pin.name()),
                };
                if !drivers.contains(&driver) {
                    drivers.push(driver);
                }
            }
        }
    }
    drivers.into()
}

/// The first BEL type with a two-way pin that has an input and an output to the fabric too.
fn port_buffer(names: Names<'_>) -> Option<IdString> {
    let tile_types = 0..names.chipdb.num_tile_types() as i32;
    let mut bels = tile_types.flat_map(|index| names.chipdb.bels_of_type(index));
    let buffer = bels.find(|bel| {
        let has = |direction: PortType| {
            let mut pins = bel.pins.get().iter();
            pins.any(|pin| pin.dir() == direction as i32)
        };
        has(PortType::InOut) && has(PortType::In) && has(PortType::Out)
    });
    buffer.map(|bel| names.id(bel.bel_type()))
}

fn is_output(direction: i32) -> bool {
    direction == PortType::Out as i32
}

fn is_input(direction: i32) -> bool {
    direction == PortType::In as i32
}

struct TileReader<'a> {
    names: Names<'a>,
    chip_bels: &'a [BelDataPod],
    chip_pips: &'a [PipDataPod],
    luts: &'a [LutPorts],
    registers: &'a FxHashSet<IdString>,
}

impl TileReader<'_> {
    fn read(&self, facts: Option<&device_section::TileType>) -> DeviceTile {
        let bels = self.chip_bels;
        let mut luts: Vec<Option<LutBel>> = bels.iter().map(|bel| self.lut_bel(bel)).collect();
        let Some(facts) = facts else {
            self.pair_up(&mut luts, &SiteWires::default());
            let unplaced = luts.into_iter().map(|lut| DeviceBel { place: None, lut });
            return DeviceTile {
                bels: unplaced.collect(),
                site_wires: SiteWires::default(),
                slots: Box::default(),
                pips: Box::default(),
            };
        };
        let pips = self.pip_classes(facts);
        let mut site_wires = SiteWires::default();
        for (pip, &class) in self.chip_pips.iter().zip(&pips) {
            site_wires.add(class, [pip.src_wire, pip.dst_wire]);
        }
        self.pair_up(&mut luts, &site_wires);
        let places = self.bel_places(facts);
        DeviceTile {
            slots: self.slots(facts, &pips),
            bels: (places.into_iter().zip(luts))
                .map(|(place, lut)| DeviceBel { place, lut })
                .collect(),
            site_wires,
            pips: match pips.iter().all(|&class| class == PipClass::Routing) {
                true => Box::default(),
                false => pips.into_boxed_slice(),
            },
        }
    }

    fn ports_of(&self, bel: &BelDataPod) -> Option<&LutPorts> {
        let cell_type = self.names.id(bel.bel_type());
        self.luts.iter().find(|lut| lut.cell_type() == cell_type)
    }

    fn lut_bel(&self, bel: &BelDataPod) -> Option<LutBel> {
        let cell_type = self.names.id(bel.bel_type());
        let mut types = self.luts.iter();
        let lut_type = types.position(|lut| lut.cell_type() == cell_type)?;
        let lut = &self.luts[lut_type];
        let mut pins = bel.pins.get().iter();
        Some(LutBel {
            lut_type,
            takes_memory: pins.any(|pin| lut.role(self.names.id(pin.name())) == LutRole::WritePort),
            pair: None,
        })
    }

    fn pin_wire(&self, bel: i32, name: IdString) -> Option<Wire> {
        let mut pins = self.chip_bels[bel as usize].pins.get().iter();
        pins.find(|pin| self.names.id(pin.name()) == name)
            .map(|pin| pin.wire())
    }

    /// Join the LUT BELs that share the wire of their first input.
    fn pair_up(&self, luts: &mut [Option<LutBel>], site_wires: &SiteWires) {
        let mut wide: FxHashMap<i32, _> = FxHashMap::default();
        let mut narrow = Vec::new();
        for (index, bel) in (0..).zip(self.chip_bels) {
            let Some(ports) = self.ports_of(bel).filter(|ports| ports.is_fracturable()) else {
                continue;
            };
            let first = self.pin_wire(index, ports.inputs()[0]);
            let first = first.expect("a LUT BEL has the first table input");
            if let Some(output) = self.pin_wire(index, ports.output()) {
                let other = wide.insert(first, (index, output));
                assert!(
                    other.is_none(),
                    "two LUT BELs with the full output share an input wire in a tile type. \
                     Correct the producer of the device section."
                );
            } else {
                let lower = ports.lower_output();
                let lower = lower.and_then(|output| self.pin_wire(index, output));
                narrow.push((first, index, lower.expect("a LUT BEL has an output")));
            }
        }
        for (first, index, lower) in narrow {
            let &(partner, output) = wide.get(&first).expect(
                "a LUT BEL with the lower output shares its inputs with one that has the full \
                 output. Correct the producer of the device section.",
            );
            let not_ours = self.registers_behind(output, site_wires);
            let mut own_registers = self.registers_behind(lower, site_wires);
            own_registers.retain(|register| !not_ours.contains(register));
            for (bel, pair) in [
                (
                    index,
                    LutPair {
                        half: LutHalf::Narrow,
                        partner,
                        own_registers: own_registers.into(),
                    },
                ),
                (
                    partner,
                    LutPair {
                        half: LutHalf::Wide,
                        partner: index,
                        own_registers: Box::default(),
                    },
                ),
            ] {
                let lut = luts[bel as usize].as_mut();
                lut.expect("both halves are LUT BELs").pair = Some(pair);
            }
        }
    }

    /// The registers that `output` reaches inside its site.
    fn registers_behind(&self, output: Wire, site_wires: &SiteWires) -> Vec<i32> {
        let reached = site_wires.reached(output, |wire| &wire.downhill);
        let bels = (0..).zip(self.chip_bels);
        bels.filter(|(_, bel)| {
            let mut pins = bel.pins.get().iter();
            self.registers.contains(&self.names.id(bel.bel_type()))
                && pins.any(|pin| is_input(pin.dir()) && reached.contains(&pin.wire()))
        })
        .map(|(index, _)| index)
        .collect()
    }

    fn pip_classes(&self, facts: &device_section::TileType) -> Vec<PipClass> {
        let site_of = site_of_wire(facts);
        let blocked: FxHashSet<u32> = facts.blocked_pips.iter().copied().collect();
        let variants: FxHashMap<u32, u8> = facts
            .sites
            .iter()
            .flat_map(|site| numbered(&site.variants))
            .flat_map(|(variant, facts)| facts.pips.iter().map(move |&pip| (pip, variant)))
            .collect();
        let slot_inputs: FxHashMap<Wire, (u16, u8)> = (0..)
            .zip(&facts.lut_inputs)
            .flat_map(|(slot, wires)| {
                let wires = (0..).zip(wires);
                wires.map(move |(input, &wire)| (wire as Wire, (slot, input)))
            })
            .collect();
        let table_inputs = self.table_inputs();
        let classify = |index: u32, src: Wire, dst: Wire| {
            if blocked.contains(&index) {
                return PipClass::Blocked;
            }
            match (site_of.get(&src), site_of.get(&dst)) {
                (None, None) => slot_inputs
                    .get(&src)
                    .map_or(PipClass::Routing, |&(slot, _)| PipClass::LutThrough(slot)),
                (None, Some(_)) => match (slot_inputs.get(&src), table_inputs.get(&dst)) {
                    (Some(&(slot, from)), Some(&to)) => {
                        PipClass::LutPermutation(LutPermutationPip { slot, from, to })
                    }
                    _ => PipClass::SiteEntry,
                },
                (Some(_), None) => PipClass::SiteExit,
                (Some(&site), Some(_)) => PipClass::SiteInternal(SitePlace {
                    site,
                    variant: variants.get(&index).copied().unwrap_or(0),
                }),
            }
        };
        (0..)
            .zip(self.chip_pips)
            .map(|(index, pip)| classify(index, pip.src_wire, pip.dst_wire))
            .collect()
    }

    /// The table input that each wire on a LUT BEL is.
    fn table_inputs(&self) -> FxHashMap<Wire, u8> {
        let bels = (0..).zip(self.chip_bels);
        bels.filter_map(|(index, bel)| Some((index, self.ports_of(bel)?)))
            .flat_map(|(index, ports)| {
                let inputs = (0..).zip(ports.inputs());
                inputs.filter_map(move |(input, &name)| Some((self.pin_wire(index, name)?, input)))
            })
            .collect()
    }

    fn bel_places(&self, facts: &device_section::TileType) -> Vec<Option<SitePlace>> {
        let site_of = site_of_wire(facts);
        let variants: FxHashMap<u32, u8> = facts
            .sites
            .iter()
            .flat_map(|site| numbered(&site.variants))
            .flat_map(|(variant, facts)| facts.bels.iter().map(move |&bel| (bel, variant)))
            .collect();
        (0..)
            .zip(self.chip_bels)
            .map(|(index, bel): (u32, _)| {
                let pin = bel.pins.get().first()?;
                Some(SitePlace {
                    site: *site_of.get(&pin.wire())?,
                    variant: variants.get(&index).copied().unwrap_or(0),
                })
            })
            .collect()
    }

    fn slots(&self, facts: &device_section::TileType, pips: &[PipClass]) -> Box<[LutSlot]> {
        let mut fed: Vec<FxHashSet<i32>> = vec![FxHashSet::default(); facts.lut_inputs.len()];
        for (pip, class) in self.chip_pips.iter().zip(pips) {
            if let PipClass::LutPermutation(permutation) = class {
                fed[usize::from(permutation.slot)].insert(pip.dst_wire);
            }
        }
        fed.into_iter()
            .map(|wires| {
                let is_fed = |index: i32, ports: &LutPorts| {
                    let mut inputs = ports.inputs().iter();
                    inputs.any(|&input| {
                        self.pin_wire(index, input)
                            .is_some_and(|wire| wires.contains(&wire))
                    })
                };
                let bels: Vec<(i32, &LutPorts)> = (0..)
                    .zip(self.chip_bels)
                    .filter_map(|(index, bel)| Some((index, self.ports_of(bel)?)))
                    .filter(|&(index, ports)| is_fed(index, ports))
                    .collect();
                let (_, ports) = bels.first().expect(
                    "a PIP connects the wires of a LUT slot to a LUT BEL. \
                     Correct the producer of the device section.",
                );
                LutSlot {
                    cell_type: ports.cell_type(),
                    bels: bels.iter().map(|&(index, _)| index).collect(),
                }
            })
            .collect()
    }
}

/// The variants of a site with their numbers, from 1.
fn numbered(
    variants: &[device_section::Variant],
) -> impl Iterator<Item = (u8, &device_section::Variant)> {
    (1..).zip(variants)
}

fn site_of_wire(facts: &device_section::TileType) -> FxHashMap<Wire, u16> {
    let sites = (0..).zip(&facts.sites);
    sites
        .flat_map(|(index, site)| site.wires.iter().map(move |&wire| (wire as Wire, index)))
        .collect()
}

/// `None` when a BEL of this type is outside every site.
fn site_register(
    chipdb: &ChipDb,
    tile_types: &[DeviceTile],
    bel_type: IdString,
) -> Option<SiteRegister> {
    let (mut bels, mut entries) = (0, 0);
    for (index, tile) in (0..).zip(tile_types) {
        let mut sites: FxHashMap<u16, Vec<&BelDataPod>> = FxHashMap::default();
        for (data, bel) in chipdb.bels_of_type(index).iter().zip(&tile.bels) {
            if data.bel_type() == bel_type.index() {
                sites.entry(bel.place?.site).or_default().push(data);
            }
        }
        for registers in sites.into_values() {
            bels += registers.len();
            entries += data_entries(&registers, &tile.site_wires);
        }
    }
    (bels > 0).then(|| SiteRegister {
        bel_type,
        inputs_per_bel: entries as f64 / bels as f64,
    })
}

/// The site inputs that reach an input that `registers`, which share a site, do not share.
fn data_entries(registers: &[&BelDataPod], site_wires: &SiteWires) -> usize {
    let mut uses: FxHashMap<Wire, usize> = FxHashMap::default();
    let pins = registers.iter().flat_map(|bel| bel.pins.get());
    for pin in pins.filter(|pin| is_input(pin.dir())) {
        *uses.entry(pin.wire()).or_default() += 1;
    }
    let is_entry = |wire: &Wire| site_wires.get(*wire).is_some_and(|wire| wire.entry);
    let own = uses.into_iter().filter(|&(_, uses)| uses == 1);
    let entries: FxHashSet<Wire> = own
        .flat_map(|(wire, _)| site_wires.reached(wire, |wire| &wire.uphill))
        .filter(is_entry)
        .collect();
    entries.len()
}

impl Context {
    pub(crate) fn logic_cells(&self) -> &[LogicCell] {
        self.chipdb()
            .device()
            .map_or(&[], |section| &section.logic_cells)
    }

    /// The logic cell whose BELs hold cells of `cell_type`.
    pub(crate) fn logic_cell(&self, cell_type: IdString) -> Option<&LogicCell> {
        let cells = self.logic_cells().iter();
        let mut cells = cells.filter(|cell| cell.bel_type == self.name_of(cell_type));
        cells.next()
    }

    /// Whether `port` addresses the table of a LUT or a logic cell of `cell_type`.
    pub(crate) fn is_table_input(&self, cell_type: IdString, port: IdString) -> bool {
        let lut = self.device().lut(cell_type);
        let logic = self.logic_cell(cell_type);
        lut.is_some_and(|lut| lut.inputs().contains(&port))
            || logic
                .is_some_and(|logic| logic.inputs.iter().any(|input| input == self.name_of(port)))
    }

    pub(crate) fn contexts(&self) -> Option<&Contexts> {
        self.chipdb().device()?.contexts.as_ref()
    }

    /// Whether wires hold a value from one configuration context into the next.
    pub(crate) fn has_context_crossings(&self) -> bool {
        self.contexts().is_some()
    }

    pub(crate) fn is_context_crossing(&self, wire: WireId) -> bool {
        self.contexts()
            .is_some_and(|contexts| self.chipdb().wire_type(wire) == contexts.crossing_wire_type)
    }

    /// Whether the packages have pads, and none of their BELs has a pin for the pad. The wires
    /// cannot show the pad of a port then, so the netlist and the constraints name its BEL.
    pub(crate) fn pads_have_a_name_only(&self) -> Result<bool, PackageError> {
        let chipdb = self.chipdb();
        let pads = chipdb.package_pad_bels()?;
        let has_pad_pin = |&bel: &BelId| {
            let mut pins = chipdb.bel_pins(bel).iter();
            pins.any(|pin| pin.dir() == PortType::InOut as i32)
        };
        Ok(!pads.is_empty() && !pads.iter().any(has_pad_pin))
    }
}
