use std::iter::Sum;
use std::num::NonZeroU64;
use std::ops::{Add, Mul};

/// LUT positions of slices. A carry chain needs one site per bit, even where the
/// LUT function already exists elsewhere.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Sites(pub u64);

/// DSP blocks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Dsps(pub u64);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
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

quantity!(Sites Dsps Picoseconds);

/// An amount of each resource.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Resources {
    pub sites: Sites,
    pub dsps: Dsps,
}

impl Add for Resources {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            sites: self.sites + other.sites,
            dsps: self.dsps + other.dsps,
        }
    }
}

impl Mul<u64> for Resources {
    type Output = Self;

    fn mul(self, count: u64) -> Self {
        Self {
            sites: self.sites * count,
            dsps: self.dsps * count,
        }
    }
}

impl Sum for Resources {
    fn sum<I: Iterator<Item = Self>>(values: I) -> Self {
        values.fold(Self::default(), Self::add)
    }
}

/// The delay to the lowest bit of a word, and the time that a carry needs from
/// there to the highest bit. Carries in adders that follow each other overlap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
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

    pub fn beside(self, other: Self) -> Self {
        let lowest_bit = self.lowest_bit.max(other.lowest_bit);
        Self {
            lowest_bit,
            carry: self.total().max(other.total()).saturating_sub(lowest_bit),
        }
    }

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
    pub dsps: Dsps,
    pub delay: Delay,
}

impl Cost {
    pub fn resources(self) -> Resources {
        Resources {
            sites: self.sites,
            dsps: self.dsps,
        }
    }

    pub fn beside(self, other: Self) -> Self {
        Self {
            sites: self.sites + other.sites,
            dsps: self.dsps + other.dsps,
            delay: self.delay.beside(other.delay),
        }
    }

    pub fn before(self, next: Self) -> Self {
        Self {
            delay: self.delay.before(next.delay),
            ..self.beside(next)
        }
    }
}

/// What a device has of each resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capacity {
    sites: NonZeroU64,
    dsps: NonZeroU64,
}

impl Picoseconds {
    pub(crate) fn scaled(self, factor: f64) -> Self {
        Self((self.0 as f64 * factor) as u64)
    }
}

impl Capacity {
    /// Returns `None` if the device lacks one of the resources.
    pub const fn new(sites: Sites, dsps: Dsps) -> Option<Self> {
        match (NonZeroU64::new(sites.0), NonZeroU64::new(dsps.0)) {
            (Some(sites), Some(dsps)) => Some(Self { sites, dsps }),
            _ => None,
        }
    }

    pub fn sites(self) -> Sites {
        Sites(self.sites.get())
    }

    pub fn dsps(self) -> Dsps {
        Dsps(self.dsps.get())
    }

    /// The share of the scarcer resource that `used` takes. More than 1 does not fit.
    pub fn utilisation(self, used: Resources) -> f64 {
        let sites = used.sites.0 as f64 / self.sites.get() as f64;
        let dsps = used.dsps.0 as f64 / self.dsps.get() as f64;
        sites.max(dsps)
    }

    /// What `used` needs beyond the device. The DSPs come first, because the
    /// estimate of the LUT sites is less exact.
    pub(crate) fn shortage(self, used: Resources) -> (Dsps, Sites) {
        (
            used.dsps.saturating_sub(self.dsps()),
            used.sites.saturating_sub(self.sites()),
        )
    }

    /// The area as one number, where a DSP is worth its share of the LUT sites.
    pub fn area(self, cost: Cost) -> Sites {
        cost.sites + Sites(cost.dsps.0 * self.sites.get() / self.dsps)
    }
}

/// The delays of single elements, each with the net in front of it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Delays {
    pub register: Picoseconds,
    pub lut: Picoseconds,
    /// A multiplication in one DSP, to its output or to the register behind it.
    pub multiply: Picoseconds,
    pub multiply_to_register: Picoseconds,
    /// From the register behind the multiplier to the output of the DSP.
    pub registered_product: Picoseconds,
    /// One more DSP that adds its product to a sum.
    pub accumulate: Picoseconds,
    /// One more DSP that computes a part of the same product.
    pub cascade: Picoseconds,
    /// How much two delays of one design have to differ, as a share, before the
    /// slower one is slower after technology mapping too.
    pub uncertainty: f64,
}

/// The LUTs that one output can use, by the number of inputs. The largest of them
/// can stand for several physical LUTs that a later step joins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LutLibrary {
    costs: Vec<LutCost>,
}

/// What a LUT of one size costs, with the net in front of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LutCost {
    pub area: u32,
    pub delay: Picoseconds,
}

impl LutLibrary {
    pub const MAX_INPUTS: usize = 8;

    /// Takes the costs for 1 input, 2 inputs and so on. Returns `None` unless they
    /// are for 2 to [`MAX_INPUTS`](Self::MAX_INPUTS) sizes, each at least as large
    /// and slow as the one before.
    pub fn new(costs: Vec<LutCost>) -> Option<Self> {
        let is_monotonic = costs
            .windows(2)
            .all(|pair| pair[0].area <= pair[1].area && pair[0].delay <= pair[1].delay);
        let has_area = costs.first().is_some_and(|smallest| smallest.area > 0);
        ((2..=Self::MAX_INPUTS).contains(&costs.len()) && is_monotonic && has_area)
            .then_some(Self { costs })
    }

    /// The number of inputs of the largest LUT.
    pub fn max_inputs(&self) -> usize {
        self.costs.len()
    }

    pub(crate) fn cost(&self, inputs: usize) -> LutCost {
        self.costs[inputs - 1]
    }

    pub(crate) fn largest(&self) -> LutCost {
        self.cost(self.max_inputs())
    }
}

/// The widest operands for which LUTs cost less than a carry chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NarrowArithmetic {
    pub sum: OperandLimit,
    pub comparison: OperandLimit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OperandLimit {
    pub variables: u32,
    /// Where one operand is a constant.
    pub with_constant: u32,
}

/// How many low bits of a word hold its value. The bits above them are zero, or
/// copies of the sign bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    pub fn times(self, other: Self) -> Self {
        Self {
            width: self.width + other.width,
            signed: self.signed || other.signed,
        }
    }

    /// The extent of the low `width` bits.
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
    fn capacity(&self) -> Capacity;

    /// An adder or a subtractor of two operands. Each bit of one operand may be a
    /// function of up to four signals at no extra cost.
    fn adder(&self, width: u32) -> Cost;

    /// A choice between up to four values.
    fn mux(&self, width: u32) -> Cost;

    /// `count` choices between two values, as part of logic that shares LUTs. The
    /// delay is that of one choice in a chain.
    fn choices(&self, width: u32, count: u64) -> Cost;

    /// `count` gates with two inputs for each bit, as part of logic that shares LUTs.
    /// The delay is that of one gate in a chain.
    fn gates(&self, width: u32, count: u64) -> Cost;

    /// A memory without its address decoders.
    fn memory(&self, depth: u64, width: u32) -> Cost;

    /// An unsigned order comparison of two variables.
    fn comparison(&self, width: u32) -> Cost;

    fn comparison_with_constant(&self, width: u32) -> Cost;

    /// A multiplier in DSPs that gives the low `width` bits of the product. Returns
    /// `None` where technology mapping uses no DSP for it.
    fn multiplier(&self, left: Extent, right: Extent, width: u32) -> Option<Cost>;

    fn delays(&self) -> Delays;

    fn luts(&self) -> LutLibrary;

    fn narrow_arithmetic(&self) -> NarrowArithmetic;
}
