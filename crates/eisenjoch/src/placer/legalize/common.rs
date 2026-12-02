//! Legalization helpers shared by every legalizer: cluster placement and shared-mux checks.

use crate::chipdb::{BelId, Loc, WireId};
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;
use crate::netlist::{CellId, NetId, PortType};
use crate::placer::PlacerError;

use rustc_hash::FxHashMap;

pub(crate) fn unbind_movable_cells(ctx: &mut Context, idx_to_cell: &[CellId]) {
    for &cell_id in idx_to_cell {
        let cell = ctx.design.cell(cell_id);
        if let Some(bel) = cell.bel {
            if !cell.bel_strength.is_locked() {
                ctx.unbind_bel(bel);
            }
        }
        if let Some(cluster) = ctx.design.clusters.get(&cell_id) {
            let children: Vec<_> = cluster.constr_children.clone();
            for child_id in children {
                let child = ctx.design.cell(child_id);
                if let Some(bel) = child.bel {
                    if !child.bel_strength.is_locked() {
                        ctx.unbind_bel(bel);
                    }
                }
            }
        }
    }
}

/// Place cluster children at exactly `root_loc + (constr_x, constr_y, constr_z)`,
/// honoring `constr_abs_z`. An unavailable slot is an error, never a fallback to
/// another BEL, so the caller can try a different root position.
pub(crate) fn place_cluster_children(
    ctx: &mut Context,
    cell_id: CellId,
    root_bel: BelId,
) -> Result<(), PlacerError> {
    let cluster = match ctx.design.clusters.get(&cell_id) {
        Some(c) => c,
        None => return Ok(()),
    };
    let children: Vec<_> = cluster.constr_children.clone();
    let root_loc = ctx.bel(root_bel).loc();

    for child_id in children {
        let (child_type, constr_x, constr_y, constr_z, constr_abs_z) = {
            let child = ctx.design.cell(child_id);
            (
                child.cell_type,
                child.constr_x,
                child.constr_y,
                child.constr_z,
                child.constr_abs_z,
            )
        };
        let want_x = root_loc.x + constr_x;
        let want_y = root_loc.y + constr_y;
        let want_z = if constr_abs_z {
            constr_z
        } else {
            root_loc.z + constr_z
        };

        let candidate = ctx
            .bucket_bel_at(child_type, Loc::new(want_x, want_y, want_z))
            .filter(|&b| ctx.bel(b).is_available());

        // STRONG, as upstream binds cluster-constrained cells, keeps children refinable.
        let mut placed = false;
        if let Some(bel_id) = candidate {
            if ctx.bind_bel(bel_id, child_id, PlaceStrength::Strong) {
                placed = true;
            }
        }

        if !placed {
            let child_name = ctx.name_of(ctx.design.cell(child_id).name).to_owned();
            let root_name = ctx.name_of(ctx.design.cell(cell_id).name).to_owned();
            let child_type_name = ctx.name_of(child_type).to_owned();
            return Err(PlacerError::PlacementFailed(format!(
                "Cannot place cluster child {} of root {}: required BEL slot \
                 ({},{},{}) of type {} is unavailable (root at ({},{},{}), \
                 constr_offset=({},{},{}){})",
                child_name,
                root_name,
                want_x,
                want_y,
                want_z,
                child_type_name,
                root_loc.x,
                root_loc.y,
                root_loc.z,
                constr_x,
                constr_y,
                constr_z,
                if constr_abs_z { ", abs_z" } else { "" },
            )));
        }
    }

    Ok(())
}

/// `(driver_wire, net)` for each output port of `cell_id` driving a live net,
/// as if bound to `bel`.
pub(crate) fn cell_driver_wires(
    ctx: &Context,
    cell_id: CellId,
    bel: BelId,
) -> Vec<(WireId, NetId)> {
    let cell = ctx.design.cell(cell_id);
    let ports: Vec<(IdString, PortType, Option<NetId>)> = cell
        .ports()
        .iter()
        .map(|(name, data)| (*name, data.port_type(), data.net()))
        .collect();

    let bel_view = ctx.bel(bel);
    let mut out = Vec::with_capacity(2);
    for (name, ptype, net_opt) in ports {
        if !matches!(ptype, PortType::Out | PortType::InOut) {
            continue;
        }
        let Some(net_id) = net_opt else { continue };
        let net = ctx.net(net_id);
        if !net.is_alive() || net.num_users() == 0 {
            continue;
        }
        if net.driver_cell_port().map(|p| p.cell) != Some(cell_id) {
            continue;
        }
        if let Some(w) = bel_view.pin_wire(name) {
            out.push((w.id(), net_id));
        }
    }
    out
}

/// `(sink_wire, net)` for each input port of `cell_id` on a live net. Catches
/// xc7 shared input muxes, which the driver-only check misses.
pub(crate) fn cell_user_wires(ctx: &Context, cell_id: CellId, bel: BelId) -> Vec<(WireId, NetId)> {
    let cell = ctx.design.cell(cell_id);
    let ports: Vec<(IdString, PortType, Option<NetId>)> = cell
        .ports()
        .iter()
        .map(|(name, data)| (*name, data.port_type(), data.net()))
        .collect();

    let bel_view = ctx.bel(bel);
    let mut out = Vec::with_capacity(8);
    for (name, ptype, net_opt) in ports {
        if !matches!(ptype, PortType::In | PortType::InOut) {
            continue;
        }
        let Some(net_id) = net_opt else { continue };
        let net = ctx.net(net_id);
        if !net.is_alive() {
            continue;
        }
        if matches!(ptype, PortType::InOut)
            && net.driver_cell_port().map(|p| p.cell) == Some(cell_id)
        {
            continue;
        }
        if let Some(w) = bel_view.pin_wire(name) {
            out.push((w.id(), net_id));
        }
    }
    out
}

pub(crate) fn cell_pin_wires(ctx: &Context, cell_id: CellId, bel: BelId) -> Vec<(WireId, NetId)> {
    let mut out = cell_driver_wires(ctx, cell_id, bel);
    out.extend(cell_user_wires(ctx, cell_id, bel));
    out
}

pub fn cell_pin_wires_pub(ctx: &Context, cell_id: CellId, bel: BelId) -> Vec<(WireId, NetId)> {
    cell_pin_wires(ctx, cell_id, bel)
}

/// Routing-node ownership claimed by placed cells' BEL-pin wires, driver and
/// user. Two cells may share a node (an xc7 shared mux) only if it carries one
/// net; otherwise the router would later reject the pre-reservation.
pub(crate) struct DriverNodeRegistry {
    /// Keyed by canonical node wire.
    claimed: FxHashMap<WireId, NetId>,
}

impl DriverNodeRegistry {
    fn with_capacity(pins: usize) -> Self {
        Self {
            claimed: FxHashMap::with_capacity_and_hasher(pins, Default::default()),
        }
    }

    /// Claims of every cell already bound, such as packer-fixed BUFGs and IOs.
    pub fn seed_from_bound(ctx: &Context) -> Self {
        let bound: Vec<(CellId, BelId)> = ctx
            .design
            .iter_alive_cells()
            .filter_map(|(cid, cell)| cell.bel.map(|b| (cid, b)))
            .collect();
        // Order-of-magnitude pin estimate, to avoid repeated rehashing.
        let mut reg = Self::with_capacity(bound.len() * 8);
        for (cid, bel) in bound {
            reg.record(ctx, cid, bel);
        }
        reg
    }

    #[inline]
    pub(super) fn lookup(&self, ctx: &Context, wire: WireId) -> Option<NetId> {
        self.claimed
            .get(&ctx.chipdb().canonical_wire(wire))
            .copied()
    }

    #[inline]
    fn insert(&mut self, ctx: &Context, wire: WireId, net: NetId) {
        self.claimed.insert(ctx.chipdb().canonical_wire(wire), net);
    }

    /// True iff `cell_id` at `bel` claims no node already owned by another net.
    pub fn is_legal(&self, ctx: &Context, cell_id: CellId, bel: BelId) -> bool {
        for (w, net) in cell_pin_wires(ctx, cell_id, bel) {
            if let Some(existing) = self.lookup(ctx, w) {
                if existing != net {
                    return false;
                }
            }
        }
        true
    }

    /// Call after a successful `bind_bel`.
    pub fn record(&mut self, ctx: &Context, cell_id: CellId, bel: BelId) {
        for (w, net) in cell_pin_wires(ctx, cell_id, bel) {
            self.insert(ctx, w, net);
        }
    }

    /// `is_legal` against a precomputed [`CellPinTemplate`].
    pub fn is_legal_template(&self, ctx: &Context, template: &CellPinTemplate, bel: BelId) -> bool {
        for &(port_canon, net) in &template.pin_ports {
            let Some(w) = ctx.bel_pin_wire_canon(bel, port_canon) else {
                continue;
            };
            let w = w.id();
            if let Some(existing) = self.lookup(ctx, w) {
                if existing != net {
                    return false;
                }
            }
        }
        true
    }
}

/// A cell's shared-mux-relevant ports, built once and reused for every BEL candidate.
pub(crate) struct CellPinTemplate {
    /// `(canonical constid of the port name, net)`.
    pub pin_ports: Vec<(i32, NetId)>,
}

pub(crate) fn build_cell_pin_template(ctx: &Context, cell_id: CellId) -> CellPinTemplate {
    let cell = ctx.design.cell(cell_id);
    let mut pin_ports: Vec<(i32, NetId)> = Vec::with_capacity(8);
    // A port name unknown to the chipdb can match no BEL pin; drop it once here.
    let canon = |name: IdString| ctx.chipdb().constid_for_name(ctx.name_of(name));
    for (name, data) in cell.ports().iter() {
        let port_type = data.port_type();
        let Some(net_id) = data.net() else { continue };
        let net = ctx.net(net_id);
        if !net.is_alive() {
            continue;
        }
        match port_type {
            PortType::Out => {
                if net.num_users() == 0 {
                    continue;
                }
                if net.driver_cell_port().map(|p| p.cell) != Some(cell_id) {
                    continue;
                }
                if let Some(c) = canon(*name) {
                    pin_ports.push((c, net_id));
                }
            }
            PortType::InOut => {
                let is_driver = net.driver_cell_port().map(|p| p.cell) == Some(cell_id);
                if is_driver && net.num_users() == 0 {
                    continue;
                }
                if let Some(c) = canon(*name) {
                    pin_ports.push((c, net_id));
                }
            }
            PortType::In => {
                if let Some(c) = canon(*name) {
                    pin_ports.push((c, net_id));
                }
            }
        }
    }
    CellPinTemplate { pin_ports }
}

/// Pin templates for a cluster root and each constrained child, built once per
/// movable cell before the ring search.
pub(crate) struct CellLegalityCache {
    pub root_template: CellPinTemplate,
    /// `(child_id, child_cell_type, constr_x, constr_y, constr_z, constr_abs_z, template)`
    pub children: Vec<(CellId, IdString, i32, i32, i32, bool, CellPinTemplate)>,
}

pub(crate) fn build_cell_legality_cache(ctx: &Context, root_id: CellId) -> CellLegalityCache {
    let root_template = build_cell_pin_template(ctx, root_id);
    let mut children: Vec<(CellId, IdString, i32, i32, i32, bool, CellPinTemplate)> = Vec::new();
    if let Some(cluster) = ctx.design.clusters.get(&root_id) {
        for &child_id in &cluster.constr_children {
            let child = ctx.design.cell(child_id);
            children.push((
                child_id,
                child.cell_type,
                child.constr_x,
                child.constr_y,
                child.constr_z,
                child.constr_abs_z,
                build_cell_pin_template(ctx, child_id),
            ));
        }
    }
    CellLegalityCache {
        root_template,
        children,
    }
}

/// Dry run: would binding the root at `root_bel` and each child at its
/// constraint offset, as `place_cluster_children` will, conflict with existing
/// claims? Call only when `root_bel` is available; the registry is not mutated.
pub(crate) fn cluster_is_legal_cached(
    ctx: &Context,
    registry: &DriverNodeRegistry,
    cache: &CellLegalityCache,
    root_bel: BelId,
) -> bool {
    if !registry.is_legal_template(ctx, &cache.root_template, root_bel) {
        return false;
    }
    if cache.children.is_empty() {
        return true;
    }
    let root_loc = ctx.bel(root_bel).loc();
    for (_, child_type, cx, cy, cz, abs_z, child_template) in &cache.children {
        let want_x = root_loc.x + cx;
        let want_y = root_loc.y + cy;
        let want_z = if *abs_z { *cz } else { root_loc.z + cz };
        let Some(child_bel) = ctx.bucket_bel_at(*child_type, Loc::new(want_x, want_y, want_z))
        else {
            return false;
        };
        if !ctx.bel(child_bel).is_available() {
            return false;
        }
        if !registry.is_legal_template(ctx, child_template, child_bel) {
            return false;
        }
    }
    true
}

pub(crate) fn cluster_is_legal(
    ctx: &Context,
    registry: &DriverNodeRegistry,
    root_id: CellId,
    root_bel: BelId,
) -> bool {
    if !registry.is_legal(ctx, root_id, root_bel) {
        return false;
    }
    let Some(cluster) = ctx.design.clusters.get(&root_id) else {
        return true;
    };
    let root_loc = ctx.bel(root_bel).loc();
    let children: Vec<CellId> = cluster.constr_children.clone();
    for child_id in children {
        let (child_type, constr_x, constr_y, constr_z, constr_abs_z) = {
            let child = ctx.design.cell(child_id);
            (
                child.cell_type,
                child.constr_x,
                child.constr_y,
                child.constr_z,
                child.constr_abs_z,
            )
        };
        let want_x = root_loc.x + constr_x;
        let want_y = root_loc.y + constr_y;
        let want_z = if constr_abs_z {
            constr_z
        } else {
            root_loc.z + constr_z
        };
        let Some(child_bel) = ctx.bucket_bel_at(child_type, Loc::new(want_x, want_y, want_z))
        else {
            return false;
        };
        if !ctx.bel(child_bel).is_available() {
            return false;
        }
        if !registry.is_legal(ctx, child_id, child_bel) {
            return false;
        }
    }
    true
}

/// Fails on the first pair of placed cells whose BEL pin wires claim the same
/// routing node for different nets.
pub(crate) fn verify_shared_mux_legality(ctx: &Context) -> Result<(), PlacerError> {
    let mut seen: FxHashMap<WireId, (CellId, NetId)> = FxHashMap::default();
    let bound: Vec<(CellId, BelId)> = ctx
        .design
        .iter_alive_cells()
        .filter_map(|(cid, cell)| cell.bel.map(|b| (cid, b)))
        .collect();

    for (cid, bel) in bound {
        for (w, net) in cell_pin_wires(ctx, cid, bel) {
            let node = ctx.chipdb().canonical_wire(w);
            if let Some(&(other_cid, other_net)) = seen.get(&node) {
                if other_net != net {
                    return Err(PlacerError::PlacementFailed(format!(
                        "Shared-mux conflict: {} and {} both claim node {:?}",
                        describe_cell(ctx, cid),
                        describe_cell(ctx, other_cid),
                        node,
                    )));
                }
            } else {
                seen.insert(node, (cid, net));
            }
        }
    }
    Ok(())
}

fn describe_cell(ctx: &Context, cid: CellId) -> String {
    let cell = ctx.design.cell(cid);
    let name = ctx.name_of(cell.name).to_owned();
    let Some(root_id) = cell.cluster else {
        return format!("cell {}", name);
    };
    if root_id == cid {
        return format!("cell {} (cluster root)", name);
    }
    let root_name = ctx.name_of(ctx.design.cell(root_id).name);
    format!(
        "cell {} (cluster child of {}, constr_offset=({},{},{}){})",
        name,
        root_name,
        cell.constr_x,
        cell.constr_y,
        cell.constr_z,
        if cell.constr_abs_z { ", abs_z" } else { "" },
    )
}

/// Verify every cluster child sits at exactly `root_loc + (constr_x, constr_y, constr_z)`.
/// Run before `verify_shared_mux_legality`: a misplaced child usually surfaces
/// there too, and the cluster error names the cause.
pub(crate) fn verify_cluster_placement(ctx: &Context) -> Result<(), PlacerError> {
    let cluster_roots: Vec<CellId> = ctx.design.clusters.keys().copied().collect();

    for root_id in cluster_roots {
        let cluster = ctx.design.clusters.get(&root_id).expect("root just listed");
        let root_cell = ctx.design.cell(root_id);
        let root_name = ctx.name_of(root_cell.name).to_owned();

        let Some(root_bel) = root_cell.bel else {
            return Err(PlacerError::PlacementFailed(format!(
                "Cluster root {} is not bound to any BEL",
                root_name,
            )));
        };
        let root_loc = ctx.bel(root_bel).loc();

        let children: Vec<CellId> = cluster.constr_children.clone();
        for child_id in children {
            let child = ctx.design.cell(child_id);
            let child_name = ctx.name_of(child.name).to_owned();

            let Some(child_bel) = child.bel else {
                return Err(PlacerError::PlacementFailed(format!(
                    "Cluster child {} (root {}) is not bound to any BEL",
                    child_name, root_name,
                )));
            };
            let child_loc = ctx.bel(child_bel).loc();

            let want_x = root_loc.x + child.constr_x;
            let want_y = root_loc.y + child.constr_y;
            let want_z = if child.constr_abs_z {
                child.constr_z
            } else {
                root_loc.z + child.constr_z
            };

            if child_loc.x != want_x || child_loc.y != want_y || child_loc.z != want_z {
                return Err(PlacerError::PlacementFailed(format!(
                    "Cluster constraint violated: child {} of root {} is at \
                     ({},{},{}) but should be at ({},{},{}) \
                     (root at ({},{},{}), constr_offset=({},{},{}){})",
                    child_name,
                    root_name,
                    child_loc.x,
                    child_loc.y,
                    child_loc.z,
                    want_x,
                    want_y,
                    want_z,
                    root_loc.x,
                    root_loc.y,
                    root_loc.z,
                    child.constr_x,
                    child.constr_y,
                    child.constr_z,
                    if child.constr_abs_z { ", abs_z" } else { "" },
                )));
            }
        }
    }
    Ok(())
}
