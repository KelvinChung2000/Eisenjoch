const SLOT_BITS: u32 = 24;
const SLOT_MASK: u32 = (1 << SLOT_BITS) - 1;

/// A handle to one slot of a [`super::slots::Slots`]. The generation tells a reused slot apart.
pub(super) trait SlotId: Copy {
    const KIND: &'static str;

    fn new(slot: u32, generation: u8) -> Self;
    fn generation(self) -> u8;
    fn index(self) -> usize;
}

macro_rules! slot_id {
    ($id:ident, $kind:literal) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
        pub struct $id(u32);

        impl $id {
            pub const NONE: Self = Self(u32::MAX);

            #[inline]
            pub const fn from_raw(raw: u32) -> Self {
                Self(raw)
            }

            #[inline]
            pub const fn raw(self) -> u32 {
                self.0
            }

            #[inline]
            pub const fn slot(self) -> u32 {
                self.0 & SLOT_MASK
            }

            #[inline]
            pub const fn is_none(self) -> bool {
                self.0 == u32::MAX
            }

            #[inline]
            pub const fn is_some(self) -> bool {
                !self.is_none()
            }
        }

        impl SlotId for $id {
            const KIND: &'static str = $kind;

            #[inline]
            fn new(slot: u32, generation: u8) -> Self {
                Self((u32::from(generation) << SLOT_BITS) | (slot & SLOT_MASK))
            }

            #[inline]
            fn generation(self) -> u8 {
                (self.0 >> SLOT_BITS) as u8
            }

            #[inline]
            fn index(self) -> usize {
                self.slot() as usize
            }
        }
    };
}

slot_id!(CellId, "cell");
slot_id!(NetId, "net");
