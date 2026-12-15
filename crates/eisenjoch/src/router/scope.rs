//! What one routing request may change: the nets to route, less the wires they held when
//! it started.

use super::net::{restore_net, snapshot_net, unroute_net, NetSnapshot};
use super::RouterError;
use crate::chipdb::WireId;
use crate::context::Context;
use crate::netlist::NetId;
use rustc_hash::FxHashMap;
use std::collections::hash_map::Entry;

pub struct RouteScope {
    nets: Vec<NetId>,
    held: FxHashMap<NetId, NetSnapshot>,
}

impl RouteScope {
    /// Records the wires `nets` hold now. Fails with [`RouterError::RepeatedNet`] when a net
    /// repeats.
    pub fn new(ctx: &Context, nets: &[NetId]) -> Result<Self, RouterError> {
        let mut held = FxHashMap::default();
        for &net in nets {
            match held.entry(net) {
                Entry::Occupied(_) => {
                    return Err(RouterError::RepeatedNet(
                        ctx.name_of(ctx.net(net).name_id()).to_owned(),
                    ))
                }
                Entry::Vacant(slot) => {
                    slot.insert(snapshot_net(ctx, net));
                }
            }
        }
        Ok(Self {
            nets: nets.to_vec(),
            held,
        })
    }

    pub fn nets(&self) -> &[NetId] {
        &self.nets
    }

    pub fn contains(&self, net: NetId) -> bool {
        self.held.contains_key(&net)
    }

    /// True iff [`Self::rip_up`] of the net on `wire` would free it. False for a free wire.
    pub fn can_rip(&self, ctx: &Context, wire: WireId) -> bool {
        let Some((owner, _)) = ctx.wire_binding(wire) else {
            return false;
        };
        self.held
            .get(&owner)
            .is_some_and(|held| !held.wires.contains_key(&wire))
            && ctx.net(owner).wires().contains_key(&wire)
    }

    /// True iff `net` holds no wire beyond those it held at the start.
    pub(crate) fn has_not_grown(&self, ctx: &Context, net: NetId) -> bool {
        ctx.net(net).wires().len() == self.held_by(net).wires.len()
    }

    /// Rips `net` up to the wires it held at the start; panics on a net outside the scope.
    pub fn rip_up(&self, ctx: &mut Context, net: NetId) {
        unroute_net(ctx, net);
        restore_net(ctx, self.held_by(net));
    }

    /// Runs `run` and, when it fails, rips every net of the scope up before returning the error.
    pub fn attempt<T>(
        self,
        ctx: &mut Context,
        run: impl FnOnce(&mut Context, &Self) -> Result<T, RouterError>,
    ) -> Result<T, RouterError> {
        let outcome = run(ctx, &self);
        if outcome.is_err() {
            for &net in &self.nets {
                self.rip_up(ctx, net);
            }
        }
        outcome
    }

    fn held_by(&self, net: NetId) -> &NetSnapshot {
        self.held
            .get(&net)
            .expect("a router only rips up nets of its scope")
    }
}
