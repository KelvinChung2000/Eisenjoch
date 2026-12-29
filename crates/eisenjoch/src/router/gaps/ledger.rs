//! What the paths of the gaps ask of nodes and configuration bits.

use std::collections::BTreeSet;
use std::hash::Hash;

use rustc_hash::FxHashMap;

use super::configuration::ConfigBit;
use super::search::Path;
use crate::chipdb::{PipId, WireId};
use crate::netlist::NetId;

/// What a path asks of one resource. Paths share the resource when their demands agree.
pub(super) trait Demand: Copy + Eq {
    fn agrees(self, other: Self) -> bool;
}

/// The value of a configuration bit.
impl Demand for bool {
    fn agrees(self, other: Self) -> bool {
        self == other
    }
}

/// The net of a node, and the pip into it unless the path starts there.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Driver {
    pub(super) net: NetId,
    pub(super) pip: Option<PipId>,
}

impl Demand for Driver {
    fn agrees(self, other: Self) -> bool {
        let is_one_pip = match (self.pip, other.pip) {
            (Some(pip), Some(other)) => pip == other,
            _ => true,
        };
        self.net == other.net && is_one_pip
    }
}

/// The gaps whose paths make one demand.
struct Claim<D> {
    demand: D,
    gaps: BTreeSet<usize>,
}

/// The demands on each resource of one kind, and how often each resource was in conflict.
pub(super) struct Ledger<K, D> {
    claims: FxHashMap<K, Vec<Claim<D>>>,
    history: FxHashMap<K, f64>,
}

impl<K, D> Default for Ledger<K, D> {
    fn default() -> Self {
        Self {
            claims: FxHashMap::default(),
            history: FxHashMap::default(),
        }
    }
}

impl<K: Copy + Eq + Hash, D: Demand> Ledger<K, D> {
    fn add(&mut self, gap: usize, demands: &[(K, D)]) {
        for &(resource, demand) in demands {
            let claims = self.claims.entry(resource).or_default();
            match claims.iter_mut().find(|claim| claim.demand == demand) {
                Some(claim) => {
                    claim.gaps.insert(gap);
                }
                None => claims.push(Claim {
                    demand,
                    gaps: BTreeSet::from([gap]),
                }),
            }
        }
    }

    fn remove(&mut self, gap: usize, demands: &[(K, D)]) {
        for (resource, _) in demands {
            let claims = self
                .claims
                .get_mut(resource)
                .expect("a path gives back only what it claimed");
            for claim in claims.iter_mut() {
                claim.gaps.remove(&gap);
            }
            claims.retain(|claim| !claim.gaps.is_empty());
        }
    }

    fn on(&self, resource: K) -> &[Claim<D>] {
        self.claims.get(&resource).map_or(&[], Vec::as_slice)
    }

    /// The gaps other than `gap` whose demand on `resource` disagrees with `demand`.
    pub(super) fn rivals(
        &self,
        gap: usize,
        resource: K,
        demand: D,
    ) -> impl Iterator<Item = usize> + '_ {
        self.on(resource)
            .iter()
            .filter(move |claim| !claim.demand.agrees(demand))
            .flat_map(|claim| claim.gaps.iter().copied())
            .filter(move |&other| other != gap)
    }

    /// Whether a gap other than `gap` makes exactly `demand`.
    pub(super) fn is_shared(&self, gap: usize, resource: K, demand: D) -> bool {
        let mut claims = self.on(resource).iter();
        claims
            .find(|claim| claim.demand == demand)
            .is_some_and(|claim| claim.gaps.iter().any(|&other| other != gap))
    }

    pub(super) fn history(&self, resource: K) -> f64 {
        self.history.get(&resource).copied().unwrap_or(0.0)
    }

    fn update_history(&mut self, decay: f64) {
        for history in self.history.values_mut() {
            *history *= decay;
        }
        for (&resource, claims) in &self.claims {
            let mut demands = claims.iter().map(|claim| claim.demand);
            if demands.any(|demand| claims.iter().any(|other| !demand.agrees(other.demand))) {
                *self.history.entry(resource).or_default() += (claims.len() - 1) as f64;
            }
        }
    }
}

/// The demands of the paths of all gaps.
#[derive(Default)]
pub(super) struct Demands {
    pub(super) drivers: Ledger<WireId, Driver>,
    pub(super) bits: Ledger<ConfigBit, bool>,
}

impl Demands {
    pub(super) fn add(&mut self, gap: usize, path: &Path) {
        self.drivers.add(gap, &path.drivers);
        self.bits.add(gap, &path.bits);
    }

    pub(super) fn remove(&mut self, gap: usize, path: &Path) {
        self.drivers.remove(gap, &path.drivers);
        self.bits.remove(gap, &path.bits);
    }

    pub(super) fn update_history(&mut self, decay: f64) {
        self.drivers.update_history(decay);
        self.bits.update_history(decay);
    }
}
