use super::pod::{ChipInfoPartNumbersPod, ChipInfoPod};

/// A version of the chip database format that the reader accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum FormatVersion {
    V6 = 6,
    V7 = 7,
    V8 = 8,
    V9 = 9,
}

impl FormatVersion {
    pub const ALL: [Self; 4] = [Self::V6, Self::V7, Self::V8, Self::V9];

    pub(super) fn from_number(number: i32) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|&version| version as i32 == number)
    }

    pub(super) fn list() -> String {
        Self::ALL
            .map(|version| (version as i32).to_string())
            .join(", ")
    }

    /// The distance from the start of [`ChipInfoPod`] to its
    /// [`ChipInfoTailPod`](super::ChipInfoTailPod).
    pub(super) const fn tail_offset(self) -> usize {
        size_of::<ChipInfoPod>() + self.part_numbers_size()
    }

    pub(super) const fn part_numbers_size(self) -> usize {
        match self {
            Self::V6 | Self::V7 | Self::V8 => 0,
            Self::V9 => size_of::<ChipInfoPartNumbersPod>(),
        }
    }
}
