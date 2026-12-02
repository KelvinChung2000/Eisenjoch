//! PathFinder negotiation state shared by Router2 and the raster router: present
//! and history congestion costs per wire, and the usage that drives them.

use crate::chipdb::WireId;
use crate::netlist::NetId;
use rustc_hash::{FxHashMap, FxHashSet};

// ---------------------------------------------------------------------------
// Shared negotiation cost model (PathFinder-style)
// ---------------------------------------------------------------------------

/// Cost-model parameters for PathFinder-style negotiation routing.
///
/// These fields control the negotiation cost function that encourages nets
/// to find alternative paths when wires are congested.
#[derive(Clone)]
pub struct NegotiationCfg {
    /// Base cost added to every wire traversal.
    pub base_cost: f64,
    /// Multiplier applied to present-congestion penalty.
    pub present_cost_multiplier: f64,
    /// Multiplier applied to historical congestion penalty.
    pub history_cost_multiplier: f64,
    /// Initial value of the present-congestion cost factor.
    pub initial_present_cost: f64,
    /// Growth factor applied to the present-congestion cost each iteration.
    pub present_cost_growth: f64,
    /// A net that has been ripped up at least this many times becomes
    /// "sticky": the pass-level rip-up loop preserves its routing tree and
    /// instead forces the conflict partners to find paths around it. This
    /// breaks the rip-up thrash where the same net keeps getting torn down
    /// and rebuilt across passes.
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

/// Mutable state for the PathFinder-style negotiation cost model.
///
/// Tracks per-wire usage, ownership, history costs, and present-congestion
/// costs. This is generic and can be used by any router that needs
/// negotiation-based congestion resolution.
pub struct NegotiationState {
    /// Cost-model configuration.
    pub cfg: NegotiationCfg,
    /// Current present-congestion cost factor (grows each iteration).
    pub present_cost: f64,
    /// Per-wire historical congestion cost, accumulated over iterations.
    pub wire_history: FxHashMap<WireId, f64>,
    /// Per-wire current usage count (how many nets use each wire).
    pub wire_usage: FxHashMap<WireId, u32>,
    /// Per-wire owner: last net that claimed the wire. When exactly one net
    /// uses a wire, this identifies the owner (no present-cost penalty for
    /// the owner).
    pub wire_owner: FxHashMap<WireId, NetId>,
    /// External congestion hints (e.g. from placer density map).
    /// Wire -> additional cost added to wire_cost().
    pub external_hints: FxHashMap<WireId, f64>,
    /// Per-net rip-up count: how many times a net has been torn down across
    /// passes. Used to detect rip-up thrash and switch to sticky behavior.
    pub rip_up_count: FxHashMap<NetId, u32>,
    /// Nets that have ever had a partial tree at gate-entry time. Once a
    /// net hits this set, the gate refuses to rip it up again — its partial
    /// is its best bet, and rebuilding from scratch only repeats whatever
    /// failure produced the partial in the first place.
    pub ever_seen_partial: FxHashSet<NetId>,
}

impl NegotiationState {
    /// Create a new negotiation state from the given configuration.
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

    /// Record that a net has been ripped up.
    pub fn bump_rip_up(&mut self, net: NetId) {
        *self.rip_up_count.entry(net).or_default() += 1;
    }

    /// Returns true once a net has been ripped up enough times to be
    /// preserved instead of torn down again.
    pub fn is_sticky(&self, net: NetId) -> bool {
        self.rip_up_count.get(&net).copied().unwrap_or(0) >= self.cfg.sticky_ripup_threshold
    }

    /// Compute the negotiation-based cost of using a wire for a given net.
    ///
    /// The cost has four components:
    /// 1. Base cost (constant per wire).
    /// 2. Present-congestion penalty: proportional to the number of other nets
    ///    currently using the wire, scaled by the present cost factor.
    /// 3. Historical penalty: accumulated from prior iterations where the wire
    ///    was congested.
    /// 4. External hint cost: additional cost injected by external systems
    ///    (e.g. placer density maps).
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

    /// Update the historical congestion costs.
    ///
    /// For every wire that is currently used by more than one net, the excess
    /// usage (usage - 1) is added to the wire's history cost.
    pub fn update_history(&mut self) {
        // Exponentially decay all existing history so that stale congestion
        // fades out over iterations, then add fresh excess usage.
        for v in self.wire_history.values_mut() {
            *v *= 0.9;
        }
        for (&wire, &usage) in &self.wire_usage {
            if usage > 1 {
                *self.wire_history.entry(wire).or_default() += (usage - 1) as f64;
            }
        }
    }

    /// Recompute wire usage and ownership from the current design state.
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

    /// Increment usage/owner state from one net's currently routed wires.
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

    /// Decrement usage/owner state for one net's currently routed wires.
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

    /// Count one unit of demand from `net` on each of `wires`.
    pub fn add_wire_usage(&mut self, net: NetId, wires: &[WireId]) {
        for &wire in wires {
            *self.wire_usage.entry(wire).or_default() += 1;
            self.wire_owner.insert(wire, net);
        }
    }

    /// Withdraw the demand `add_wire_usage` counted, and any ownership `net` held.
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

    /// Find all nets that touch at least one congested wire (usage > 1).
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

    /// Count the number of wires with usage > 1 (congested wires).
    pub fn count_congested_wires(&self) -> usize {
        self.wire_usage.values().filter(|&&u| u > 1).count()
    }
}
