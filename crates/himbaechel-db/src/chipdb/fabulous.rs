//! What a FABulous chip database holds beyond the format that every uarch shares.

use himbaechel_chipdb::read_packed;
use zerocopy::{FromBytes, Immutable, KnownLayout, Unaligned};

use super::{BelDataPod, BelId, ChipDb, ChipDbError, PipId, RelSlice, WireId};

/// Cell type + port pair in a packing rule (matches C++ Cell_port_POD).
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct CellPortPod {
    /// Cell type (constid index).
    pub cell_type: i32,
    /// Port name (constid index).
    pub port: i32,
}

/// A packing rule stored in chipdb extra_data (matches C++ Packing_rule_POD).
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct PackingRulePod {
    pub driver: CellPortPod,
    pub user: CellPortPod,
    pub width: i32,
    pub base_z: i32,
    pub rel_x: i32,
    pub rel_y: i32,
    pub rel_z: i32,
    pub flag: i32,
}

impl PackingRulePod {
    pub const FLAG_BASE_RULE: i32 = 0x01;
    pub const FLAG_ABS_RULE: i32 = 0x02;

    #[inline]
    pub fn flag(&self) -> i32 {
        unsafe { read_packed!(*self, flag) }
    }

    #[inline]
    pub fn rel_x(&self) -> i32 {
        unsafe { read_packed!(*self, rel_x) }
    }

    #[inline]
    pub fn rel_y(&self) -> i32 {
        unsafe { read_packed!(*self, rel_y) }
    }

    #[inline]
    pub fn rel_z(&self) -> i32 {
        unsafe { read_packed!(*self, rel_z) }
    }

    #[inline]
    pub fn base_z(&self) -> i32 {
        unsafe { read_packed!(*self, base_z) }
    }
}

impl CellPortPod {
    #[inline]
    pub fn cell_type(&self) -> i32 {
        unsafe { read_packed!(*self, cell_type) }
    }

    #[inline]
    pub fn port(&self) -> i32 {
        unsafe { read_packed!(*self, port) }
    }
}

/// Chip-level extra data containing packing rules (matches C++ Chip_extra_data_POD).
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct ChipExtraDataPod {
    pub context: i32,
    pub real_bel_count: i32,
    pub packing_rules: RelSlice<PackingRulePod>,
}

/// How a FABulous BEL pin reaches the routing fabric (matches C++ `Bel_pin_flag_POD`).
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct BelPinFlagPod {
    pub pin: i32,
    pub flags: i32,
}

impl BelPinFlagPod {
    /// Only other BELs of the tile drive the pin, so its driver must share the cell's macro.
    pub const FLAG_INTERNAL: i32 = 0x01;
    /// The pin's wire is shared with pins of other BELs in the tile.
    pub const FLAG_SHARED: i32 = 0x02;
}

/// A FABulous BEL's configuration context and pin flags (matches C++ `Bel_extra_data_POD`).
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct BelExtraDataPod {
    pub context: i32,
    pub pin_flags: RelSlice<BelPinFlagPod>,
}

const _: () = {
    assert!(size_of::<CellPortPod>() == 8);
    assert!(size_of::<PackingRulePod>() == 40);
    assert!(size_of::<ChipExtraDataPod>() == 16);
    assert!(size_of::<BelPinFlagPod>() == 8);
    assert!(size_of::<BelExtraDataPod>() == 12);
};

/// A pip's place in a FABulous pseudo-pip chain, which configures as one switch-matrix feature.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PseudoPip {
    Normal,
    Start,
    Mid,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("pip {pip} has flags {flags}, and FABulous pips carry 0 to 3. Regenerate the chipdb with FABulous's chip_database_generator.")]
pub struct UnknownPipFlags {
    pub pip: PipId,
    pub flags: u32,
}

const NEXT_CYCLE_WIRE_TYPE: &str = "NEXT_CYCLE";

impl ChipDb {
    /// The pip's place in a FABulous pseudo-pip chain. Pips of other uarches are always `Normal`.
    pub fn pseudo_pip(&self, pip: PipId) -> Result<PseudoPip, UnknownPipFlags> {
        if !self.is_fabulous() {
            return Ok(PseudoPip::Normal);
        }
        match self.pip_flags(pip) {
            0 => Ok(PseudoPip::Normal),
            1 => Ok(PseudoPip::Start),
            2 => Ok(PseudoPip::Mid),
            3 => Ok(PseudoPip::End),
            flags => Err(UnknownPipFlags { pip, flags }),
        }
    }

    /// Whether the chipdb has FABulous NextCycle wires, which hold a value from one context into the next.
    pub fn has_next_cycle_wires(&self) -> bool {
        self.is_fabulous() && self.constid_for_name(NEXT_CYCLE_WIRE_TYPE).is_some()
    }

    pub fn is_next_cycle_wire(&self, wire: WireId) -> bool {
        self.is_fabulous() && self.wire_type(wire) == NEXT_CYCLE_WIRE_TYPE
    }

    /// The packing rules and the context layout. `None` on another uarch, whose chip
    /// `extra_data` has another layout, or when the chipdb has none.
    pub fn chip_extra_data(&self) -> Option<&ChipExtraDataPod> {
        self.chip_extra()
            .expect("loading checked the chip extra data")
    }

    /// The FABulous `Bel_extra_data_POD` of `bel`. Panics on another uarch, whose BEL
    /// `extra_data` has another layout, or when the BEL has none.
    pub fn fabulous_bel_extra(&self, bel: BelId) -> &BelExtraDataPod {
        assert!(
            self.is_fabulous(),
            "BEL extra data holds context and pin flags only in a FABulous chipdb"
        );
        self.bel_extra(self.bel_info(bel))
            .expect("loading checked the BEL extra data")
            .unwrap_or_else(|| {
                panic!(
                    "FABulous BEL {} has no extra data. Regenerate the chipdb with a FABulous \
                     generator that writes the BEL context and pin flags",
                    self.bel_name(bel)
                )
            })
    }

    pub(super) fn check_fabulous(&self) -> Result<(), ChipDbError> {
        self.chip_extra()?;
        if self.is_fabulous() {
            for tile_type in self.chip_info().tile_types.get() {
                for bel in tile_type.bels.get() {
                    self.bel_extra(bel)?;
                }
            }
        }
        Ok(())
    }

    fn is_fabulous(&self) -> bool {
        self.uarch() == "FABulous"
    }

    fn chip_extra(&self) -> Result<Option<&ChipExtraDataPod>, ChipDbError> {
        if !self.is_fabulous() {
            return Ok(None);
        }
        let extra =
            self.extra_data::<ChipExtraDataPod>("chip_extra", &self.chip_info_tail().extra_data)?;
        if let Some(extra) = extra {
            self.extra_list("chip_extra.packing_rules", &extra.packing_rules)?;
        }
        Ok(extra)
    }

    fn bel_extra<'a>(
        &'a self,
        bel: &'a BelDataPod,
    ) -> Result<Option<&'a BelExtraDataPod>, ChipDbError> {
        let extra = self.extra_data::<BelExtraDataPod>("bel_extra", &bel.extra_data)?;
        if let Some(extra) = extra {
            self.extra_list("bel_extra.pin_flags", &extra.pin_flags)?;
        }
        Ok(extra)
    }
}
