use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::model::{Constant, PinDirection, PipKind};
use crate::chipdb::RelSlice;

pub(super) const ABSENT: u32 = u32::MAX;

pub(super) const PIP_KINDS: [Option<PipKind>; 6] = [
    None,
    Some(PipKind::Programmable),
    Some(PipKind::Always),
    Some(PipKind::Default),
    Some(PipKind::Hint),
    Some(PipKind::Undocumented),
];
pub(super) const DIRECTIONS: [PinDirection; 2] = [PinDirection::Input, PinDirection::Output];
pub(super) const CONSTANTS: [Option<Constant>; 3] =
    [None, Some(Constant::Gnd), Some(Constant::Vcc)];
pub(super) const FLAGS: [bool; 2] = [false, true];

macro_rules! records {
    ($($name:ident { $($field:ident: $type:ty),* $(,)? })*) => {$(
        #[derive(Clone, Copy, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
        #[repr(C, packed)]
        pub(super) struct $name {
            $(pub(super) $field: $type,)*
        }
    )*};
}

records! {
    Header {
        version: u32,
        strings: RelSlice<RelSlice<u8>>,
        known_ids: RelSlice<u32>,
        parts: RelSlice<u32>,
        tiles: RelSlice<TileRecord>,
        tile_types: RelSlice<TileTypeRecord>,
    }
    TileRecord { name: u32, tile_type: u32, sites: RelSlice<u32> }
    TileTypeRecord {
        chip_type: u32,
        pips: RelSlice<PipRecord>,
        sites: RelSlice<SiteRecord>,
        features: RelSlice<FeatureRecord>,
    }
    PipRecord {
        kind: u16,
        elsewhere: u16,
        through: u32,
        feature: u32,
        needs: RelSlice<u32>,
    }
    SiteRecord { site_type: u32, prefix: u32, pins: RelSlice<PinRecord> }
    PinRecord { name: u32, wire: u32, direction: u16, constant: u16 }
    FeatureRecord { name: u32, width: u32, bits: RelSlice<BitRecord> }
    BitRecord { address: u32, number: u32, value: u32 }
}
