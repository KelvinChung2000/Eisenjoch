//! Site prices: what one more unit of a site resource costs at each tile.

use super::{Placer, PlacerError};
use crate::common::IdString;
use crate::context::{BucketPin, Context};

/// One priced site resource: a BEL of a bucket, or one of the site inputs that
/// can feed a pin from outside its site, such as AX to DX of an xc7 slice for `SLICE_FFX.D`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteResource {
    Bucket(IdString),
    Input(BucketPin),
}

/// The price of one resource at each tile, never negative, in the placer's gradient units:
/// net-weighted distance, where a tile step costs `cost_x` or `cost_y`. The price keeps a tile's
/// zone from exceeding its capacity. It can stay positive after demand falls below capacity.
#[derive(Clone, Debug)]
pub struct PriceMap {
    width: i32,
    height: i32,
    prices: Vec<Option<f64>>,
}

impl PriceMap {
    /// `prices` is laid out `[y * width + x]`.
    pub(super) fn new(width: i32, height: i32, prices: Vec<Option<f64>>) -> Self {
        assert_eq!(prices.len(), width as usize * height as usize);
        Self {
            width,
            height,
            prices,
        }
    }

    pub fn width(&self) -> i32 {
        self.width
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    /// `None` where the tile offers the placer none of the resource, or is off the grid.
    pub fn at(&self, x: i32, y: i32) -> Option<f64> {
        if !(0..self.width).contains(&x) || !(0..self.height).contains(&y) {
            return None;
        }
        self.prices[y as usize * self.width as usize + x as usize]
    }
}

/// One price map per resource that the movable cells of the placed design demand.
#[derive(Clone, Debug, Default)]
pub struct SitePrices {
    pub(super) maps: Vec<(SiteResource, PriceMap)>,
}

impl SitePrices {
    /// `None` when no movable cell demands `resource`.
    pub fn of(&self, resource: SiteResource) -> Option<&PriceMap> {
        self.iter()
            .find_map(|(priced, map)| (priced == resource).then_some(map))
    }

    pub fn iter(&self) -> impl Iterator<Item = (SiteResource, &PriceMap)> {
        self.maps.iter().map(|(resource, map)| (*resource, map))
    }
}

/// A placer that prices the sites it allocates.
pub trait PricedPlacer: Placer {
    /// Places as [`Placer::place`] does and returns the prices of the global placement that
    /// went to the legaliser. They describe that placement only: a later cell move does not
    /// update them.
    fn place_priced(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
    ) -> Result<SitePrices, PlacerError>;
}
