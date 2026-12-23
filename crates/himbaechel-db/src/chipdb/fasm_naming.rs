use std::borrow::Cow;

use zerocopy::{FromBytes, Immutable, KnownLayout, Unaligned};

use super::{BelId, ChipDb, ChipDbError, PipId, RelPtr};

/// The FASM name of a pip feature or BEL feature prefix, held in its `extra_data`.
#[derive(Copy, Clone, FromBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct FasmFeaturePod {
    /// Feature name relative to the tile (constid index).
    pub feature: i32,
}

/// Where a chipdb keeps the FASM names of its pips and BELs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FasmNaming {
    /// A `FasmFeaturePod` in each pip's and BEL's `extra_data`.
    ExtraData,
    /// FABulous's bitstream spec: pip `{src}.{dst}` and BEL prefix `{bel}`, both within the tile.
    FabulousNames,
    /// Himbächel xilinx: `extra_data` holds `XlnxPipExtraDataPOD` and `XlnxBelExtraDataPOD`,
    /// from which the uarch's `fasm.cc` derives features. Eisenjoch has no port, so none are readable.
    XilinxUnported,
}

impl FasmNaming {
    pub(super) fn of(uarch: &str) -> Self {
        match uarch {
            "FABulous" => FasmNaming::FabulousNames,
            "xilinx" => FasmNaming::XilinxUnported,
            _ => FasmNaming::ExtraData,
        }
    }
}

impl ChipDb {
    fn fasm_naming(&self) -> FasmNaming {
        FasmNaming::of(self.uarch())
    }

    /// The pip's FASM feature relative to its tile, or `None` when the chipdb carries none.
    pub fn pip_fasm_feature(&self, pip: PipId) -> Option<Cow<'_, str>> {
        match self.fasm_naming() {
            FasmNaming::FabulousNames => Some(Cow::Owned(format!(
                "{}.{}",
                self.wire_name(self.pip_src_tile_wire(pip)),
                self.wire_name(self.pip_dst_tile_wire(pip)),
            ))),
            FasmNaming::ExtraData => self
                .fasm_feature_name(&self.pip_info(pip).extra_data)
                .map(Cow::Borrowed),
            FasmNaming::XilinxUnported => None,
        }
    }

    /// The prefix of the BEL's parameter features relative to its tile, or `None` when the chipdb carries none.
    pub fn bel_fasm_prefix(&self, bel: BelId) -> Option<&str> {
        match self.fasm_naming() {
            FasmNaming::FabulousNames => Some(self.bel_name(bel)),
            FasmNaming::ExtraData => self.fasm_feature_name(&self.bel_info(bel).extra_data),
            FasmNaming::XilinxUnported => None,
        }
    }

    fn fasm_feature_name(&self, extra_data: &RelPtr<u8>) -> Option<&str> {
        let record = self
            .fasm_feature(extra_data)
            .expect("loading checked the FASM features")?;
        let name = self
            .constid_str(record.feature)
            .expect("loading checked the FASM features");
        Some(name)
    }

    fn fasm_feature(
        &self,
        extra_data: &RelPtr<u8>,
    ) -> Result<Option<&FasmFeaturePod>, ChipDbError> {
        self.extra_data("fasm_feature", extra_data)
    }

    pub(super) fn check_fasm_features(&self) -> Result<(), ChipDbError> {
        if self.fasm_naming() != FasmNaming::ExtraData {
            return Ok(());
        }
        for tile_type in self.chip_info().tile_types.get() {
            for bel in tile_type.bels.get() {
                self.fasm_feature(&bel.extra_data)?;
            }
            for pip in tile_type.pips.get() {
                self.fasm_feature(&pip.extra_data)?;
            }
        }
        Ok(())
    }
}
