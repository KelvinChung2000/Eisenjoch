//! PathFinder negotiation state shared by Router2 and the raster router: present
//! and history congestion costs per wire, and the usage that drives them.

use crate::chipdb::WireId;
use crate::netlist::NetId;
use rustc_hash::{FxHashMap, FxHashSet};

const HISTORY_DECAY: f64 = 0.9;

#[derive(Clone)]
pub struct NegotiationCfg {
    pub base_cost: f64,
    pub present_cost_multiplier: f64,
    pub history_cost_multiplier: f64,
    pub initial_present_cost: f64,
    pub present_cost_growth: f64,
    /// Rip-ups after which a net turns sticky: its tree is kept and its conflict
    /// partners reroute around it, which breaks rip-up thrash.
    pub sticky_ripup_threshold: u32,
}

impl Default for NegotiationCfg {
    fn default() -> Self {
        Self {
            base_cost: 1.0,
            present_cost_multiplier: 2.0,
            history_cost_multiplier: 1.0,
            initial_present_cost: 1.0,
            present_cost_growth: 1.5,
            sticky_ripup_threshold: 1,
        }
    }
}

pub struct NegotiationState {
    pub cfg: NegotiationCfg,
    pub present_cost: f64,
    pub wire_history: FxHashMap<WireId, f64>,
    pub wire_usage: FxHashMap<WireId, u32>,
    /// Last net to claim the wire; the owner pays no present-congestion penalty.
    pub wire_owner: FxHashMap<WireId, NetId>,
    /// Extra per-wire cost injected from outside, e.g. a placer density map.
    pub external_hints: FxHashMap<WireId, f64>,
    pub rip_up_count: FxHashMap<NetId, u32>,
    /// Nets that once reached the rip-up gate with a partial tree; the gate never rips
    /// them again, since rebuilding from scratch repeats the failure that left the partial.
    pub ever_seen_partial: FxHashSet<NetId>,
}

impl NegotiationState {
    pub fn new(cfg: NegotiationCfg) -> Self {
        let present_cost = cfg.initial_present_cost;
        Self {
            cfg,
            present_cost,
            wire_history: FxHashMap::default(),
            wire_usage: FxHashMap::default(),
            wire_owner: FxHashMap::default(),
            external_hints: FxHashMap::default(),
            rip_up_count: FxHashMap::default(),
            ever_seen_partial: FxHashSet::default(),
        }
    }

    pub fn bump_rip_up(&mut self, net: NetId) {
        *self.rip_up_count.entry(net).or_default() += 1;
    }

    pub fn is_sticky(&self, net: NetId) -> bool {
        self.rip_up_count.get(&net).copied().unwrap_or(0) >= self.cfg.sticky_ripup_threshold
    }

    pub fn wire_cost(&self, wire: WireId, net_idx: NetId) -> f64 {
        let usage = self.wire_usage.get(&wire).copied().unwrap_or(0);
        let is_own = self.wire_owner.get(&wire) == Some(&net_idx);
        let present_penalty = if is_own { 0.0 } else { usage as f64 };
        let history = self.wire_history.get(&wire).copied().unwrap_or(0.0);
        let hint = self.external_hints.get(&wire).copied().unwrap_or(0.0);
        self.cfg.base_cost
            + present_penalty * self.present_cost * self.cfg.present_cost_multiplier
            + history * self.cfg.history_cost_multiplier
            + hint
    }

    /// Decays every wire's history by `HISTORY_DECAY` so stale congestion fades,
    /// then adds each wire's excess usage (usage - 1).
    pub fn update_history(&mut self) {
        for v in self.wire_history.values_mut() {
            *v *= HISTORY_DECAY;
        }
        for (&wire, &usage) in &self.wire_usage {
            if usage > 1 {
                *self.wire_history.entry(wire).or_default() += (usage - 1) as f64;
            }
        }
    }

    pub fn update_usage(&mut self, design: &crate::netlist::Design) {
        self.wire_usage.clear();
        self.wire_owner.clear();
        for net_idx in design.iter_net_indices() {
            let net = design.net(net_idx);
            if !net.alive {
                continue;
            }
            for &wire in net.wires.keys() {
                *self.wire_usage.entry(wire).or_default() += 1;
                self.wire_owner.insert(wire, net_idx);
            }
        }
    }

    pub fn add_net_usage(&mut self, design: &crate::netlist::Design, net_idx: NetId) {
        let net = design.net(net_idx);
        if !net.alive {
            return;
        }

        for &wire in net.wires.keys() {
            *self.wire_usage.entry(wire).or_default() += 1;
            self.wire_owner.insert(wire, net_idx);
        }
    }

    pub fn remove_net_usage(&mut self, design: &crate::netlist::Design, net_idx: NetId) {
        let net = design.net(net_idx);
        if !net.alive {
            return;
        }

        for &wire in net.wires.keys() {
            if let Some(count) = self.wire_usage.get_mut(&wire) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    self.wire_usage.remove(&wire);
                    self.wire_owner.remove(&wire);
                }
            }
        }
    }

    pub fn add_wire_usage(&mut self, net: NetId, wires: &[WireId]) {
        for &wire in wires {
            *self.wire_usage.entry(wire).or_default() += 1;
            self.wire_owner.insert(wire, net);
        }
    }

    /// Withdraws demand [`Self::add_wire_usage`] counted; panics on a wire never counted.
    pub fn remove_wire_usage(&mut self, net: NetId, wires: &[WireId]) {
        for &wire in wires {
            let count = self
                .wire_usage
                .get_mut(&wire)
                .expect("only counted wires are withdrawn");
            *count -= 1;
            if *count == 0 {
                self.wire_usage.remove(&wire);
            }
            if self.wire_owner.get(&wire) == Some(&net) {
                self.wire_owner.remove(&wire);
            }
        }
    }

    pub fn find_congested_nets(&self, design: &crate::netlist::Design) -> Vec<NetId> {
        let congested_wires: rustc_hash::FxHashSet<WireId> = self
            .wire_usage
            .iter()
            .filter(|(_, &u)| u > 1)
            .map(|(&w, _)| w)
            .collect();

        if congested_wires.is_empty() {
            return Vec::new();
        }

        let mut nets = rustc_hash::FxHashSet::default();
        for net_idx in design.iter_net_indices() {
            let net = design.net(net_idx);
            if !net.alive {
                continue;
            }
            if net.wires.keys().any(|w| congested_wires.contains(w)) {
                nets.insert(net_idx);
            }
        }
        nets.into_iter().collect()
    }

    pub fn count_congested_wires(&self) -> usize {
        self.wire_usage.values().filter(|&&u| u > 1).count()
    }
}
