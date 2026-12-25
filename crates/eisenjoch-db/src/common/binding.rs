/// Higher is harder to override. Ordered because nextpnr's placers compare strengths
/// (`belStrength >= STRENGTH_STRONG`) to decide what may be ripped up.
#[derive(
    Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default, derive_more::Display,
)]
#[display(rename_all = "UPPERCASE")]
#[repr(u8)]
pub enum PlaceStrength {
    #[default]
    None = 0,
    Weak = 1,
    Strong = 2,
    Placer = 3,
    /// Set by the user or a constraints file; the placer cannot move it.
    Fixed = 4,
    /// Stronger than `Fixed`, e.g. from a bitstream.
    Locked = 5,
    User = 6,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, thiserror::Error)]
#[error("{0} is not a placement strength")]
pub struct UnknownPlaceStrength(pub i64);

impl TryFrom<i64> for PlaceStrength {
    type Error = UnknownPlaceStrength;

    fn try_from(value: i64) -> Result<Self, Self::Error> {
        [
            Self::None,
            Self::Weak,
            Self::Strong,
            Self::Placer,
            Self::Fixed,
            Self::Locked,
            Self::User,
        ]
        .into_iter()
        .find(|&strength| strength as i64 == value)
        .ok_or(UnknownPlaceStrength(value))
    }
}

impl PlaceStrength {
    #[inline]
    pub fn is_locked(self) -> bool {
        matches!(self, Self::Fixed | Self::Locked | Self::User)
    }
}
