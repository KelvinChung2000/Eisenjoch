//! The only map and set of wires, pips and nodes that hash. Their storage is private, so a faster
//! one needs a change in this file alone. A search that labels many nodes uses [`NodeMap`].
//!
//! [`NodeMap`]: super::NodeMap

use std::collections::{hash_map, hash_map::Entry, hash_set};
use std::hash::Hash;
use std::ops::Index;

use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use super::{NodeId, PipId, WireId};

mod sealed {
    pub trait Sealed {}
}

/// What a [`DeviceMap`] can have as its key.
pub trait DeviceId: sealed::Sealed + Copy + Eq + Hash {}

macro_rules! device_ids {
    ($($id:ty),*) => {$(
        impl sealed::Sealed for $id {}
        impl DeviceId for $id {}
    )*};
}

device_ids!(WireId, PipId, NodeId);

/// A value for some of the wires, pips or nodes of a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceMap<K: DeviceId, V>(FxHashMap<K, V>);

/// Some of the wires, pips or nodes of a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceSet<K: DeviceId>(FxHashSet<K>);

impl<K: DeviceId, V> Default for DeviceMap<K, V> {
    fn default() -> Self {
        Self(FxHashMap::default())
    }
}

impl<K: DeviceId> Default for DeviceSet<K> {
    fn default() -> Self {
        Self(FxHashSet::default())
    }
}

impl<K: DeviceId, V> DeviceMap<K, V> {
    pub fn with_capacity(capacity: usize) -> Self {
        Self(FxHashMap::with_capacity_and_hasher(capacity, FxBuildHasher))
    }

    #[inline]
    pub fn get(&self, key: &K) -> Option<&V> {
        self.0.get(key)
    }

    #[inline]
    pub fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        self.0.get_mut(key)
    }

    #[inline]
    pub fn contains_key(&self, key: &K) -> bool {
        self.0.contains_key(key)
    }

    #[inline]
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.0.insert(key, value)
    }

    #[inline]
    pub fn entry(&mut self, key: K) -> Entry<'_, K, V> {
        self.0.entry(key)
    }

    #[inline]
    pub fn remove(&mut self, key: &K) -> Option<V> {
        self.0.remove(key)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn iter(&self) -> hash_map::Iter<'_, K, V> {
        self.0.iter()
    }

    pub fn keys(&self) -> hash_map::Keys<'_, K, V> {
        self.0.keys()
    }

    pub fn values(&self) -> hash_map::Values<'_, K, V> {
        self.0.values()
    }

    pub fn values_mut(&mut self) -> hash_map::ValuesMut<'_, K, V> {
        self.0.values_mut()
    }

    pub fn into_values(self) -> hash_map::IntoValues<K, V> {
        self.0.into_values()
    }

    pub fn retain(&mut self, keep: impl FnMut(&K, &mut V) -> bool) {
        self.0.retain(keep);
    }

    pub fn capacity(&self) -> usize {
        self.0.capacity()
    }

    pub fn shrink_to_fit(&mut self) {
        self.0.shrink_to_fit();
    }
}

impl<K: DeviceId> DeviceSet<K> {
    #[inline]
    pub fn contains(&self, key: &K) -> bool {
        self.0.contains(key)
    }

    /// Whether `key` is new to the set.
    #[inline]
    pub fn insert(&mut self, key: K) -> bool {
        self.0.insert(key)
    }

    /// Whether the set had `key`.
    #[inline]
    pub fn remove(&mut self, key: &K) -> bool {
        self.0.remove(key)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn iter(&self) -> hash_set::Iter<'_, K> {
        self.0.iter()
    }
}

impl<K: DeviceId, V> Index<&K> for DeviceMap<K, V> {
    type Output = V;

    #[inline]
    fn index(&self, key: &K) -> &V {
        &self.0[key]
    }
}

impl<K: DeviceId, V> FromIterator<(K, V)> for DeviceMap<K, V> {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(entries: I) -> Self {
        Self(entries.into_iter().collect())
    }
}

impl<K: DeviceId> FromIterator<K> for DeviceSet<K> {
    fn from_iter<I: IntoIterator<Item = K>>(keys: I) -> Self {
        Self(keys.into_iter().collect())
    }
}

impl<K: DeviceId, V> Extend<(K, V)> for DeviceMap<K, V> {
    fn extend<I: IntoIterator<Item = (K, V)>>(&mut self, entries: I) {
        self.0.extend(entries);
    }
}

impl<K: DeviceId> Extend<K> for DeviceSet<K> {
    fn extend<I: IntoIterator<Item = K>>(&mut self, keys: I) {
        self.0.extend(keys);
    }
}

impl<K: DeviceId, V> IntoIterator for DeviceMap<K, V> {
    type Item = (K, V);
    type IntoIter = hash_map::IntoIter<K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<K: DeviceId> IntoIterator for DeviceSet<K> {
    type Item = K;
    type IntoIter = hash_set::IntoIter<K>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

impl<'a, K: DeviceId, V> IntoIterator for &'a DeviceMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = hash_map::Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl<'a, K: DeviceId> IntoIterator for &'a DeviceSet<K> {
    type Item = &'a K;
    type IntoIter = hash_set::Iter<'a, K>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}
