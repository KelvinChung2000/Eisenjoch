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

/// The area in each resource, and the delay of the slowest path.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cost {
    pub sites: Sites,
    pub dsps: Dsps,
    pub delay: Picoseconds,
}

impl Cost {
    pub fn beside(self, other: Self) -> Self {
        Self {
            sites: self.sites + other.sites,
            dsps: self.dsps + other.dsps,
            delay: self.delay.max(other.delay),
        }
    }

    pub fn before(self, next: Self) -> Self {
        Self {
            delay: self.delay + next.delay,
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

    /// The area as one number, where a DSP is worth its share of the LUT sites.
    pub fn area(self, cost: Cost) -> Sites {
        cost.sites + Sites(cost.dsps.0 * self.sites.get() / self.dsps)
    }
}

/// What word-level operators cost on a device. A pass asks it before it makes
/// a rewrite whose gain depends on the device.
pub trait TargetCosts: Send + Sync {
    fn capacity(&self) -> Capacity;

    /// An adder or a subtractor of two operands. Each bit of one operand may be a
    /// function of up to four signals at no extra cost.
    fn adder(&self, width: u32) -> Cost;

    fn mux(&self, width: u32) -> Cost;

    /// An unsigned order comparison of two variables.
    fn comparison(&self, width: u32) -> Cost;

    fn comparison_with_constant(&self, width: u32) -> Cost;

    /// A multiplier of two unsigned operands with these active widths.
    fn multiplier(&self, left: u32, right: u32) -> Cost;
}
