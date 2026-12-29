use hashbrown::HashTable;
use rustc_hash::FxBuildHasher;
use std::hash::BuildHasher;

/// Finds the number of a name without a copy of the name. `name_of` is the same
/// function in every call.
pub(crate) struct NameIndex(HashTable<u32>);

impl NameIndex {
    /// The names of `0..count`, which the chip database reader has checked to be unique.
    pub(crate) fn new<'n>(count: usize, name_of: impl Fn(u32) -> &'n str) -> Self {
        let hash = |number: &u32| FxBuildHasher.hash_one(name_of(*number));
        let mut numbers = HashTable::with_capacity(count);
        for number in (0..).take(count) {
            numbers.insert_unique(hash(&number), number, hash);
        }
        Self(numbers)
    }

    pub(crate) fn find<'n>(&self, name: &str, name_of: impl Fn(u32) -> &'n str) -> Option<u32> {
        let same_name = |number: &u32| name_of(*number) == name;
        self.0
            .find(FxBuildHasher.hash_one(name), same_name)
            .copied()
    }
}
