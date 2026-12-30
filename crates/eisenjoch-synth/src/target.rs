use std::collections::{BTreeMap, BTreeSet};
use std::iter::Sum;
use std::num::NonZeroU64;
use std::ops::{Add, Div, Mul};

use serde::{Deserialize, Serialize};

/// LUT positions of slices. A carry chain needs one site per bit, even where the
/// LUT function already exists elsewhere.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Sites(pub u64);

/// The type of BEL of a block that a device has few of, by its place among those that the
/// cells of the technology take.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockKind(pub(crate) usize);

/// Blocks of each kind, such as DSPs and block RAMs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocks([u64; Self::MAX_KINDS]);

impl Blocks {
    pub const MAX_KINDS: usize = 4;
    pub const NONE: Self = Self([0; Self::MAX_KINDS]);

    pub(crate) fn of(kind: BlockKind, count: u64) -> Self {
        let mut blocks = Self::NONE;
        blocks.0[kind.0] = count;
        blocks
    }

    pub fn total(self) -> u64 {
        self.0.iter().sum()
    }

    fn with(self, other: Self, join: impl Fn(u64, u64) -> u64) -> Self {
        Self(std::array::from_fn(|kind| {
            join(self.0[kind], other.0[kind])
        }))
    }

    pub(crate) fn saturating_sub(self, other: Self) -> Self {
        self.with(other, u64::saturating_sub)
    }

    /// So many blocks of each kind in `self` that a design never takes all.
    fn endless(self) -> Self {
        Self(self.0.map(|count| if count > 0 { u64::MAX } else { 0 }))
    }

    /// The blocks of one kind.
    pub(crate) fn count(self, kind: BlockKind) -> u64 {
        self.0[kind.0]
    }

    /// The blocks of the kinds that `others` has.
    pub(crate) fn of_kinds_in(self, others: Self) -> Self {
        self.with(others, |count, other| if other > 0 { count } else { 0 })
    }

    /// Whether there are blocks of each kind.
    pub(crate) fn kinds(self) -> [bool; Self::MAX_KINDS] {
        self.0.map(|count| count > 0)
    }

    /// The part of the blocks in `capacity` that these are, where the parts of the kinds
    /// add up with `join`.
    fn share(self, capacity: Self, join: impl Fn(f64, f64) -> f64) -> f64 {
        let used = self
            .0
            .iter()
            .zip(&capacity.0)
            .filter(|(used, _)| **used > 0);
        let shares = used.map(|(used, capacity)| *used as f64 / *capacity as f64);
        shares.fold(0.0, join)
    }
}

impl Add for Blocks {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        self.with(other, u64::add)
    }
}

impl Mul<u64> for Blocks {
    type Output = Self;

    fn mul(self, count: u64) -> Self {
        Self(self.0.map(|blocks| blocks * count))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Picoseconds(pub u64);

macro_rules! quantity {
    ($($name:ident)*) => {$(
        impl Add for $name {
            type Output = Self;

            fn add(self, other: Self) -> Self {
                Self(self.0 + other.0)
            }
        }

        impl $name {
            #[must_use]
    pub fn saturating_sub(self, other: Self) -> Self {
                Self(self.0.saturating_sub(other.0))
            }
        }

        impl Mul<u64> for $name {
            type Output = Self;

            fn mul(self, count: u64) -> Self {
                Self(self.0 * count)
            }
        }

        impl Sum for $name {
            fn sum<I: Iterator<Item = Self>>(values: I) -> Self {
                values.fold(Self::default(), Self::add)
            }
        }
    )*};
}

quantity!(Sites Picoseconds);

/// An amount of each resource.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Resources {
    pub sites: Sites,
    /// Those of `sites` that have to hold a memory.
    pub memory_sites: Sites,
    pub blocks: Blocks,
}

impl Add for Resources {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            sites: self.sites + other.sites,
            memory_sites: self.memory_sites + other.memory_sites,
            blocks: self.blocks + other.blocks,
        }
    }
}

impl Mul<u64> for Resources {
    type Output = Self;

    fn mul(self, count: u64) -> Self {
        Self {
            sites: self.sites * count,
            memory_sites: self.memory_sites * count,
            blocks: self.blocks * count,
        }
    }
}

/// The part of each of `parts` equal shares.
impl Div<u64> for Resources {
    type Output = Self;

    fn div(self, parts: u64) -> Self {
        Self {
            sites: Sites(self.sites.0 / parts),
            memory_sites: Sites(self.memory_sites.0 / parts),
            blocks: Blocks(self.blocks.0.map(|count| count / parts)),
        }
    }
}

impl Resources {
    /// The LUT sites, those that hold a memory, and then the blocks of each kind.
    pub(crate) fn amounts(self) -> impl Iterator<Item = u64> {
        let sites = [self.sites.0, self.memory_sites.0];
        sites.into_iter().chain(self.blocks.0)
    }

    pub(crate) fn from_amounts(mut amounts: impl Iterator<Item = u64>) -> Self {
        let mut next = || amounts.next().expect("each resource has an amount");
        Self {
            sites: Sites(next()),
            memory_sites: Sites(next()),
            blocks: Blocks(std::array::from_fn(|_| next())),
        }
    }

    pub(crate) fn saturating_sub(self, other: Self) -> Self {
        Self {
            sites: self.sites.saturating_sub(other.sites),
            memory_sites: self.memory_sites.saturating_sub(other.memory_sites),
            blocks: self.blocks.saturating_sub(other.blocks),
        }
    }

    /// Whether cells for memories find a place. Other LUT sites do not limit them, because
    /// an estimate says how many of those the logic takes.
    pub(crate) fn fit_in(self, free: Self) -> bool {
        self.memory_sites <= free.memory_sites
            && self.blocks.saturating_sub(free.blocks) == Blocks::NONE
    }
}

impl Sum for Resources {
    fn sum<I: Iterator<Item = Self>>(values: I) -> Self {
        values.fold(Self::default(), Self::add)
    }
}

/// The delay to the lowest bit of a word, and the time that a carry needs from
/// there to the highest bit. Carries in adders that follow each other overlap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delay {
    pub lowest_bit: Picoseconds,
    pub carry: Picoseconds,
}

impl Delay {
    /// The same delay for every bit.
    pub fn of_all_bits(delay: Picoseconds) -> Self {
        Self {
            lowest_bit: delay,
            carry: Picoseconds(0),
        }
    }

    pub fn total(self) -> Picoseconds {
        self.lowest_bit + self.carry
    }

    #[must_use]
    pub fn beside(self, other: Self) -> Self {
        let lowest_bit = self.lowest_bit.max(other.lowest_bit);
        Self {
            lowest_bit,
            carry: self.total().max(other.total()).saturating_sub(lowest_bit),
        }
    }

    #[must_use]
    pub fn before(self, next: Self) -> Self {
        Self {
            lowest_bit: self.lowest_bit + next.lowest_bit,
            carry: self.carry.max(next.carry),
        }
    }
}

/// The area in each resource, and the delay of the slowest path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cost {
    pub sites: Sites,
    pub blocks: Blocks,
    pub delay: Delay,
}

impl Cost {
    pub fn resources(self) -> Resources {
        Resources {
            sites: self.sites,
            memory_sites: Sites(0),
            blocks: self.blocks,
        }
    }

    #[must_use]
    pub fn beside(self, other: Self) -> Self {
        Self {
            sites: self.sites + other.sites,
            blocks: self.blocks + other.blocks,
            delay: self.delay.beside(other.delay),
        }
    }

    #[must_use]
    pub fn before(self, next: Self) -> Self {
        Self {
            delay: self.delay.before(next.delay),
            ..self.beside(next)
        }
    }
}

/// What a device lacks for a cell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Missing {
    pub(crate) bels: BTreeSet<String>,
    /// The shapes that need them, by their places.
    pub(crate) shapes: BTreeSet<usize>,
    /// Whether no other shape is left.
    pub(crate) is_whole_cell: bool,
}

impl Missing {
    pub(crate) fn bels(&self) -> String {
        let bels: Vec<_> = self.bels.iter().map(String::as_str).collect();
        format!("`{}`", bels.join("` or `"))
    }
}

/// A device as a technology sees it. [`Technology::device`](crate::Technology::device)
/// reads it from a chip database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// What sets the prices.
    capacity: Capacity,
    /// What limits a design.
    resources: Resources,
    /// The number of cells in the longest chain, by the name of the cell.
    chains: BTreeMap<String, usize>,
    /// The cells that the device cannot hold in each of their shapes, by their names.
    missing: BTreeMap<String, Missing>,
}

impl Device {
    pub(crate) fn new(
        capacity: Capacity,
        memory_sites: Sites,
        chains: BTreeMap<String, usize>,
        missing: BTreeMap<String, Missing>,
    ) -> Self {
        Self {
            capacity,
            resources: Resources {
                sites: capacity.sites(),
                memory_sites,
                blocks: capacity.blocks(),
            },
            chains,
            missing,
        }
    }

    pub fn capacity(&self) -> Capacity {
        self.capacity
    }

    /// The part of the LUT sites that can hold memories and shift registers.
    pub fn memory_sites(&self) -> Sites {
        self.resources.memory_sites
    }

    pub(crate) fn resources(&self) -> Resources {
        self.resources
    }

    /// The number of cells in the longest chain that wires connect, for a cell that has
    /// one.
    pub fn chain_length(&self, cell: &str) -> Option<usize> {
        self.chains.get(cell).copied()
    }

    /// Whether the device has the BELs of a shape of a cell. Each pass takes only such shapes.
    pub(crate) fn offers(&self, cell: &str, shape: usize) -> bool {
        let missing = self.missing(cell);
        missing.is_none_or(|missing| !missing.shapes.contains(&shape))
    }

    pub(crate) fn missing(&self, cell: &str) -> Option<&Missing> {
        self.missing.get(cell)
    }

    pub(crate) fn all_missing(&self) -> &BTreeMap<String, Missing> {
        &self.missing
    }

    pub(crate) fn offers_the_cells_of(&self, other: &Self) -> bool {
        self.missing == other.missing
    }

    /// A warning for each cell that the device lacks a BEL for. The chip database cannot
    /// tell an absent block from a wrong name in the cell file.
    pub(crate) fn warnings(&self) -> impl Iterator<Item = String> + '_ {
        self.missing.iter().map(|(cell, missing)| {
            let (needs, unused) = match missing.is_whole_cell {
                true => ("the cell", "the cell"),
                false => ("some shapes of the cell", "these shapes"),
            };
            let bels = missing.bels();
            format!(
                "The device has no {bels} BEL for {needs} `{cell}`, so the mapping does not use {unused}. \
                 If the device has such a block, correct the `bel` in the cell file."
            )
        })
    }

    /// The same device with the capacity of one LUT site.
    pub(crate) fn of_one_site(&self) -> Self {
        Self {
            capacity: Capacity::new(Sites(1), Blocks::NONE).expect("the device has a site"),
            ..self.clone()
        }
    }

    /// The same device where memories never lack LUT sites, or blocks of a kind that it has.
    pub(crate) fn with_endless_memories(&self) -> Self {
        Self {
            resources: Resources {
                memory_sites: Sites(u64::MAX),
                blocks: self.resources.blocks.endless(),
                ..self.resources
            },
            ..self.clone()
        }
    }
}

/// What a device has of each resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capacity {
    sites: NonZeroU64,
    blocks: Blocks,
}

impl Picoseconds {
    pub(crate) fn scaled(self, factor: f64) -> Self {
        Self((self.0 as f64 * factor) as u64)
    }
}

impl Capacity {
    /// Returns `None` if the device has no LUT sites.
    pub const fn new(sites: Sites, blocks: Blocks) -> Option<Self> {
        match NonZeroU64::new(sites.0) {
            Some(sites) => Some(Self { sites, blocks }),
            None => None,
        }
    }

    pub fn sites(self) -> Sites {
        Sites(self.sites.get())
    }

    pub fn blocks(self) -> Blocks {
        self.blocks
    }

    /// The share of the scarcest resource that `used` takes. More than 1 does not fit.
    pub fn utilisation(self, used: Resources) -> f64 {
        let sites = used.sites.0 as f64 / self.sites.get() as f64;
        sites.max(used.blocks.share(self.blocks, f64::max))
    }

    /// What `used` needs beyond the device. The blocks come first, because the
    /// estimate of the LUT sites is less exact.
    pub(crate) fn shortage(self, used: Resources) -> (u64, Sites) {
        let blocks = used.blocks.saturating_sub(self.blocks);
        (blocks.total(), used.sites.saturating_sub(self.sites()))
    }

    /// The LUT sites that take the same share of the device as `blocks`.
    pub(crate) fn sites_worth(self, blocks: Blocks) -> f64 {
        blocks.share(self.blocks, f64::add) * self.sites.get() as f64
    }

    /// The area as one number, where a block is worth its share of the LUT sites.
    pub fn area(self, cost: Cost) -> Sites {
        cost.sites + Sites(self.sites_worth(cost.blocks) as u64)
    }
}

/// What a cell takes of a device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct Footprint {
    /// The LUT sites that nothing else can use.
    pub(crate) area: f64,
    /// The part of the area that needs LUT sites which can hold a memory.
    pub(crate) memory_area: f64,
    pub(crate) blocks: Blocks,
}

impl Footprint {
    /// The LUT sites, where a block is worth its share of them. A device without the
    /// block has no finite number of them.
    pub(crate) fn sites(self, capacity: Capacity) -> f64 {
        self.area + capacity.sites_worth(self.blocks)
    }

    pub(crate) fn of_cells(self, cells: usize) -> Resources {
        let sites = |area: f64| Sites((cells as f64 * area).ceil() as u64);
        Resources {
            sites: sites(self.area),
            memory_sites: sites(self.memory_area),
            blocks: self.blocks * cells as u64,
        }
    }
}

/// Logic around cells that shares its LUTs, by the number of its bits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AddedLogic {
    /// Gates with two inputs.
    pub gates: usize,
    /// Choices between two values.
    pub choices: usize,
    pub registers: usize,
}

impl Add for AddedLogic {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            gates: self.gates + other.gates,
            choices: self.choices + other.choices,
            registers: self.registers + other.registers,
        }
    }
}

impl AddedLogic {
    /// What compares two addresses and an enable.
    pub(crate) fn comparison(address: usize) -> Self {
        Self {
            gates: 2 * address,
            ..Self::default()
        }
    }

    /// What shows a word of `width` bits in the place of another one.
    pub(crate) fn choice(width: usize) -> Self {
        Self {
            choices: width,
            ..Self::default()
        }
    }

    pub(crate) fn registers(count: usize) -> Self {
        Self {
            registers: count,
            ..Self::default()
        }
    }

    pub(crate) fn is_at_most(self, other: Self) -> bool {
        self.gates <= other.gates
            && self.choices <= other.choices
            && self.registers <= other.registers
    }
}

/// The delays of LUTs and registers, each with the net in front of it, and what one LUT
/// takes in.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Delays {
    pub register: Picoseconds,
    pub lut: Picoseconds,
    pub lut_inputs: f64,
    /// The signals that the LUT of an adder takes in for one bit of an operand.
    pub leaves_in_adder: f64,
}

/// The delays of a cell that multiplies, each with the net in front of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DspDelays {
    /// To the output of the cell, or to the register behind the multiplier.
    pub multiply: Picoseconds,
    pub multiply_to_register: Picoseconds,
    /// From the register behind the multiplier to the output of the cell.
    pub registered_product: Picoseconds,
    /// From an addend to the output, if the cell has an adder.
    pub accumulate: Picoseconds,
    /// One more cell that adds its product to that of the cell before it.
    pub cascade: Picoseconds,
}

/// The index of a cell that multiplies in [`TargetCosts::dsps`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DspId(pub(crate) usize);

/// The widest operands that a cell multiplies, by the signs of both.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Widths(pub(crate) [[[u32; 2]; 2]; 2]);

impl Widths {
    pub(crate) fn widest(&self, [left, right]: [bool; 2]) -> [u32; 2] {
        self.0[usize::from(left)][usize::from(right)]
    }

    /// The bits that unsigned operands leave free in the ports of the cell.
    pub(crate) fn padding(&self, signs: [bool; 2]) -> [u32; 2] {
        let (most, widest) = (self.widest([true; 2]), self.widest(signs));
        [0, 1].map(|at| most[at].saturating_sub(widest[at]))
    }
}

/// The laws and the costs of a described cell that multiplies.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Dsp {
    /// The name of the description, and the index of the shape in it.
    pub(crate) cell: String,
    pub(crate) shape: usize,
    pub(crate) footprint: Footprint,
    pub(crate) widths: Widths,
    /// The shifts to the right on the way from one cell to the next.
    pub(crate) shifts: Vec<u32>,
    pub(crate) adder: Option<DspAdder>,
    pub(crate) delays: DspDelays,
}

/// The adder behind the multipliers of a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DspAdder {
    /// The width of the sums that the cell can give.
    pub(crate) width: u32,
    /// The products that one cell adds up.
    pub(crate) products: usize,
    /// Whether it can add a product from the register behind the multiplier.
    pub(crate) adds_registered_products: bool,
}

/// A multiplier in DSPs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Multiplier {
    pub cost: Cost,
    /// The cell, if one computes the whole product.
    pub only_cell: Option<DspId>,
}

/// What logic in front of an adder or a register chooses from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Choice {
    TwoValues,
    /// Zero and three values, as a digit of a multiplier does.
    Digit,
}

/// The LUTs that one output can use, by the number of inputs. The largest of them
/// can stand for several physical LUTs that a later step joins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LutLibrary {
    costs: Vec<LutCost>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LutLibraryError {
    #[error("A technology has LUTs of {0} sizes. Give the costs for 1 input, 2 inputs and so on, up to between 2 and {max} inputs.", max = LutLibrary::MAX_INPUTS)]
    Sizes(usize),
    #[error("The LUT with {0} inputs has no area. Give its cell an `area` of at least 1 in the cell file.")]
    NoArea(usize),
    #[error("The LUT with {inputs} inputs has {delays} delays. Give one for each input.")]
    Delays { inputs: usize, delays: usize },
    #[error("An input of the LUT with {0} inputs is slower than the input before it. Connect the slowest pin of the cell to `A[0]` in the map file, and the fastest one to the highest bit.")]
    SlowInput(usize),
    #[error("The LUT with {0} inputs is smaller or faster than the one with an input less. Give it at least the same `area` in the cell file, and at least the same delays in the SDF file.")]
    NotMonotonic(usize),
}

impl TryFrom<Vec<LutCost>> for LutLibrary {
    type Error = LutLibraryError;

    /// Takes the costs for 1 input, 2 inputs and so on.
    fn try_from(costs: Vec<LutCost>) -> Result<Self, LutLibraryError> {
        if !(2..=Self::MAX_INPUTS).contains(&costs.len()) {
            return Err(LutLibraryError::Sizes(costs.len()));
        }
        if costs[0].area == 0 {
            return Err(LutLibraryError::NoArea(1));
        }
        for (inputs, cost) in (1..).zip(&costs) {
            let delays = cost.delays.len();
            if delays != inputs {
                return Err(LutLibraryError::Delays { inputs, delays });
            }
            if !cost.delays.is_sorted_by(|one, next| one >= next) {
                return Err(LutLibraryError::SlowInput(inputs));
            }
        }
        let shrinks = |pair: &[LutCost]| {
            let mut delays = pair[0].delays.iter().zip(&pair[1].delays[1..]);
            pair[1].area < pair[0].area || delays.any(|(fewer, more)| more < fewer)
        };
        match costs.windows(2).position(shrinks) {
            Some(index) => Err(LutLibraryError::NotMonotonic(index + 2)),
            None => Ok(Self { costs }),
        }
    }
}

/// What a LUT of one size costs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LutCost {
    pub area: u32,
    /// The delay from each input, the slowest first, with the net in front of it.
    pub delays: Vec<Picoseconds>,
}

impl LutCost {
    /// When the output settles, for inputs in the order in which they settle.
    pub(crate) fn settling(&self, inputs: &[Picoseconds]) -> Picoseconds {
        let paths = inputs.iter().zip(&self.delays);
        let paths = paths.map(|(input, delay)| *input + *delay);
        paths.max().unwrap_or_default()
    }
}

impl LutLibrary {
    pub const MAX_INPUTS: usize = 8;

    /// The number of inputs of the largest LUT.
    pub fn max_inputs(&self) -> usize {
        self.costs.len()
    }

    pub(crate) fn cost(&self, inputs: usize) -> &LutCost {
        &self.costs[inputs - 1]
    }

    /// The delay from the fastest input of the largest LUT.
    pub(crate) fn least_delay(&self) -> Picoseconds {
        let delays = &self.cost(self.max_inputs()).delays;
        delays.last().copied().unwrap_or_default()
    }

    /// The number of inputs of the largest LUT that costs no more than the smallest.
    pub(crate) fn cheap_inputs(&self) -> usize {
        let costs = self.costs.iter();
        costs
            .take_while(|cost| cost.area == self.costs[0].area)
            .count()
    }
}

/// The widest operands for which LUTs cost less than a carry chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct OperandLimit {
    variables: u32,
    /// Where one operand is a constant.
    with_constant: u32,
}

impl OperandLimit {
    pub(crate) const SUM: Self = Self {
        variables: 3,
        with_constant: 6,
    };
    pub(crate) const COMPARISON: Self = Self {
        variables: 8,
        with_constant: 64,
    };

    pub(crate) fn admits(self, width: u32, has_constant: bool) -> bool {
        width
            <= match has_constant {
                true => self.with_constant,
                false => self.variables,
            }
    }
}

/// How many low bits of a word hold its value. The bits above them are zero, or
/// copies of the sign bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Extent {
    pub width: u32,
    pub signed: bool,
}

impl Extent {
    pub fn unsigned(width: u32) -> Self {
        Self {
            width,
            signed: false,
        }
    }

    pub fn signed(width: u32) -> Self {
        Self {
            width,
            signed: true,
        }
    }

    /// The smallest extent that holds the values of both.
    #[must_use]
    pub fn including(self, other: Self) -> Self {
        let signed = self.signed || other.signed;
        let width = |extent: Self| extent.width + u32::from(signed && !extent.signed);
        Self {
            width: width(self).max(width(other)),
            signed,
        }
    }

    /// The extent of the sum of `count` values with this extent.
    pub(crate) fn with_carries(self, count: usize) -> Self {
        Self {
            width: self.width + count.next_power_of_two().trailing_zeros(),
            ..self
        }
    }

    /// The extent of the product.
    #[must_use]
    pub fn times(self, other: Self) -> Self {
        Self {
            width: self.width + other.width,
            signed: self.signed || other.signed,
        }
    }

    /// The extent of the low `width` bits.
    #[must_use]
    pub fn within(self, width: u32) -> Self {
        if self.width < width {
            self
        } else {
            Self::unsigned(width)
        }
    }
}

/// What word-level operators cost on a device. A pass asks it before it makes
/// a rewrite whose gain depends on the device.
pub trait TargetCosts: Send + Sync {
    fn device(&self) -> &Device;

    fn capacity(&self) -> Capacity {
        self.device().capacity()
    }

    fn adder(&self, width: u32) -> Cost;

    fn subtractor(&self, width: u32) -> Cost;

    /// An adder with a choice between values in front of one operand.
    fn adder_of_choice(&self, width: u32, choice: Choice) -> Cost;

    /// A choice between values.
    fn mux(&self, width: u32, choice: Choice) -> Cost;

    /// `count` choices between two values, as part of logic that shares LUTs.
    fn choices(&self, width: u32, count: u64) -> Sites;

    /// `count` gates with two inputs for each bit, as part of logic that shares LUTs.
    fn gates(&self, width: u32, count: u64) -> Sites;

    /// The LUT sites of logic around cells.
    fn added_logic(&self, logic: AddedLogic) -> f64;

    /// A memory without its address decoders.
    fn memory(&self, depth: u64, width: u32, read: Read) -> Cost;

    /// An unsigned order comparison of two variables.
    fn comparison(&self, width: u32) -> Cost;

    fn comparison_with_constant(&self, width: u32) -> Cost;

    /// The cells that multiply, without those that the device lacks.
    fn dsps(&self) -> &[Dsp];

    /// A multiplier in DSPs that gives the low `width` bits of the product. Returns
    /// `None` where technology mapping uses no DSP for it.
    fn multiplier(&self, left: Extent, right: Extent, width: u32) -> Option<Multiplier>;

    fn delays(&self) -> Delays;
}

/// When a memory gives the word at an address.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Read {
    AfterAddress,
    AfterClock,
}

impl Read {
    pub(crate) fn with_latency(latency: u32) -> Self {
        match latency {
            0 => Self::AfterAddress,
            _ => Self::AfterClock,
        }
    }
}
