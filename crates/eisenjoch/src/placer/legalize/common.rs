//! Legalization helpers shared by every legalizer: cluster placement and shared-mux checks.

use crate::chipdb::{BelId, Loc, WireId};
use crate::common::{IdString, PlaceStrength};
use crate::context::{Context, LutPorts};
use crate::netlist::{CellId, NetId, PortType};
use crate::placer::PlacerError;

use rustc_hash::FxHashMap;

/// Manhattan radius at which a nearest-BEL search gives up.
pub(super) const MAX_SEARCH_RADIUS: i32 = 200;

/// Offsets at Manhattan distance `radius`, column by column, the positive `dy` first.
pub(crate) fn manhattan_ring(radius: i32) -> impl Iterator<Item = (i32, i32)> {
    (-radius..=radius).flat_map(move |dx| {
        let dy = radius - dx.abs();
        std::iter::once((dx, dy)).chain((dy != 0).then_some((dx, -dy)))
    })
}

pub(super) fn distance_sq(bel_x: i32, bel_y: i32, cell_x: f64, cell_y: f64) -> f64 {
    let dx = f64::from(bel_x) - cell_x;
    let dy = f64::from(bel_y) - cell_y;
    dx * dx + dy * dy
}

fn cluster_children(ctx: &Context, root: CellId) -> Vec<CellId> {
    ctx.design
        .clusters
        .get(&root)
        .map_or_default(|cluster| cluster.constr_children.clone())
}

/// Tiles that the cluster of `root` covers. One for a lone cell.
pub(super) fn tiles_covered(ctx: &Context, root: CellId) -> usize {
    let children = cluster_children(ctx, root).into_iter();
    let offsets = children.map(|child| ctx.cluster_offset(child));
    let mut tiles: Vec<(i32, i32)> = offsets.map(|at| (at.x, at.y)).collect();
    tiles.push((0, 0));
    tiles.sort_unstable();
    tiles.dedup();
    tiles.len()
}

pub(super) fn unbind_movable_cells(ctx: &mut Context, roots: &[CellId]) {
    for &root in roots {
        for cell_id in std::iter::once(root).chain(cluster_children(ctx, root)) {
            let cell = ctx.design.cell(cell_id);
            let movable_bel = cell.bel.filter(|_| !cell.bel_strength.is_locked());
            if let Some(bel) = movable_bel {
                ctx.unbind_bel(bel);
            }
        }
    }
}

/// Indices into `cells` by cell type.
pub(super) fn group_by_type(ctx: &Context, cells: &[CellId]) -> FxHashMap<IdString, Vec<usize>> {
    let mut groups: FxHashMap<IdString, Vec<usize>> = FxHashMap::default();
    for (index, &cell) in cells.iter().enumerate() {
        let cell_type = ctx.design.cell(cell).cell_type;
        groups.entry(cell_type).or_default().push(index);
    }
    groups
}

/// False for a type without a BEL bucket: the router ties off VCC_DRV and GND_DRV
/// through PIPs. Fails when the bucket holds fewer than `n_cells` BELs.
pub(super) fn has_bel_bucket(
    ctx: &Context,
    cell_type: IdString,
    n_cells: usize,
) -> Result<bool, PlacerError> {
    let capacity = ctx.bucket_bel_list(cell_type).len();
    if capacity == 0 || capacity >= n_cells {
        return Ok(capacity > 0);
    }
    Err(PlacerError::NoBelsAvailable(format!(
        "{} (need {n_cells} BELs but only {capacity} total capacity)",
        ctx.name_of(cell_type),
    )))
}

pub(super) fn bind_cell(
    ctx: &mut Context,
    cell: CellId,
    bel: BelId,
    strength: PlaceStrength,
) -> Result<(), PlacerError> {
    if ctx.bind_bel(bel, cell, strength) {
        return Ok(());
    }
    Err(PlacerError::PlacementFailed(format!(
        "Failed to bind cell {} to BEL {bel}",
        ctx.name_of(ctx.design.cell(cell).name),
    )))
}

/// Binds `root` to `bel` and its children to their constrained slots. Returns
/// every bound member, the root first.
pub(super) fn bind_cluster(
    ctx: &mut Context,
    root: CellId,
    bel: BelId,
    root_strength: PlaceStrength,
) -> Result<Vec<(CellId, BelId)>, PlacerError> {
    bind_cell(ctx, root, bel, root_strength)?;
    let mut members = vec![(root, bel)];
    members.extend(place_cluster_children(ctx, root, bel)?);
    Ok(members)
}

/// The arch rule is per tile, so a child can turn a legal lone LUT into an illegal
/// slice. When it refuses any member, unbinds them all and returns false.
pub(super) fn keep_if_arch_valid(ctx: &mut Context, members: &[(CellId, BelId)]) -> bool {
    let valid = members
        .iter()
        .all(|&(_, bel)| ctx.is_bel_location_valid(bel));
    if !valid {
        for &(_, bel) in members.iter().rev() {
            ctx.unbind_bel(bel);
        }
    }
    valid
}

struct ChildConstraint {
    cell_type: IdString,
    offset: Loc,
    abs_z: bool,
}

impl ChildConstraint {
    fn of(ctx: &Context, cell: CellId) -> Self {
        let child = ctx.design.cell(cell);
        Self {
            cell_type: child.cell_type,
            offset: Loc::new(child.constr_x, child.constr_y, child.constr_z),
            abs_z: child.constr_abs_z,
        }
    }

    fn target_loc(&self, root: Loc) -> Loc {
        let base_z = if self.abs_z { 0 } else { root.z };
        Loc::new(
            root.x + self.offset.x,
            root.y + self.offset.y,
            base_z + self.offset.z,
        )
    }

    fn slot(&self, ctx: &Context, root: Loc) -> Option<BelId> {
        ctx.bucket_bel_at(self.cell_type, self.target_loc(root))
    }

    /// The BEL this child takes, unless it is missing or taken.
    fn free_bel(&self, ctx: &Context, root: Loc) -> Option<BelId> {
        self.slot(ctx, root)
            .filter(|&bel| ctx.bel(bel).is_available())
    }
}

impl std::fmt::Display for ChildConstraint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let abs_z = if self.abs_z { ", abs_z" } else { "" };
        write!(f, "constr_offset={}{abs_z}", self.offset)
    }
}

/// The BEL of `root`, a cluster root or a lone cell, and of each child with the root on
/// `root_bel`, whatever holds them now. `None` when one is missing, of another type or,
/// for the root, off its absolute z.
pub(crate) fn cluster_slots(
    ctx: &Context,
    root: CellId,
    root_bel: BelId,
) -> Option<Vec<(CellId, BelId)>> {
    let root_loc = ctx.bel(root_bel).loc();
    let info = ctx.design.cell(root);
    if info.constr_abs_z && root_loc.z != info.constr_z {
        return None;
    }
    let root_slot = ctx.bucket_bel_at(info.cell_type, root_loc)?;
    let mut slots = vec![(root, root_slot)];
    for child in cluster_children(ctx, root) {
        slots.push((child, ChildConstraint::of(ctx, child).slot(ctx, root_loc)?));
    }
    Some(slots)
}

/// Binds each cluster child at exactly its constrained offset from the root and
/// returns them. An unavailable slot is an error, so the caller can try another root.
/// The strength is STRONG, as upstream binds these cells, which keeps them refinable.
pub(super) fn place_cluster_children(
    ctx: &mut Context,
    root: CellId,
    root_bel: BelId,
) -> Result<Vec<(CellId, BelId)>, PlacerError> {
    let root_loc = ctx.bel(root_bel).loc();
    let mut bound = Vec::new();
    for child in cluster_children(ctx, root) {
        let constraint = ChildConstraint::of(ctx, child);
        let slot = constraint
            .free_bel(ctx, root_loc)
            .filter(|&bel| ctx.bind_bel(bel, child, PlaceStrength::Strong));
        let Some(bel) = slot else {
            return Err(PlacerError::PlacementFailed(format!(
                "Cannot place cluster child {} of root {}: required BEL slot {} of type {} \
                 is unavailable (root at {root_loc}, {constraint})",
                ctx.name_of(ctx.design.cell(child).name),
                ctx.name_of(ctx.design.cell(root).name),
                constraint.target_loc(root_loc),
                ctx.name_of(constraint.cell_type),
            )));
        };
        bound.push((child, bel));
    }
    Ok(bound)
}

/// The ports of a cell that claim the routing node of their BEL pin, as canonical
/// port names, drivers first. LUT inputs stay logical until
/// [`crate::context::fixup_lut_pairs`], so the LUT pair rule decides them instead.
/// A port name unknown to the chipdb matches no BEL pin and claims nothing.
struct PinClaims(Vec<(i32, NetId)>);

impl PinClaims {
    fn of(ctx: &Context, lut: Option<&LutPorts>, cell_id: CellId) -> Self {
        let cell = ctx.design.cell(cell_id);
        let mut claims = Vec::with_capacity(8);
        for (&port, data) in cell.ports() {
            let Some(net_id) = data.net() else { continue };
            let net = ctx.net(net_id);
            if !net.is_alive() {
                continue;
            }
            let is_driver = net.driver_cell_port().map(|pin| pin.cell) == Some(cell_id);
            let drives = match data.port_type() {
                PortType::Out => true,
                PortType::InOut => is_driver,
                PortType::In => false,
            };
            let claims_node = if drives {
                is_driver && net.num_users() > 0
            } else {
                !lut.is_some_and(|lut| lut.is_input(cell.cell_type, port))
            };
            if !claims_node {
                continue;
            }
            if let Some(canonical) = ctx.chipdb().constid_for_name(ctx.name_of(port)) {
                claims.push((drives, canonical, net_id));
            }
        }
        claims.sort_by_key(|&(drives, ..)| !drives);
        Self(
            claims
                .into_iter()
                .map(|(_, port, net)| (port, net))
                .collect(),
        )
    }

    /// `(canonical node wire, net)` of each claim with the cell on `bel`.
    fn nodes<'a>(
        &'a self,
        ctx: &'a Context,
        bel: BelId,
    ) -> impl Iterator<Item = (WireId, NetId)> + 'a {
        self.0.iter().filter_map(move |&(port, net)| {
            let wire = ctx.bel_pin_wire_canon(bel, port)?;
            Some((ctx.chipdb().canonical_wire(wire.id()), net))
        })
    }
}

pub(super) fn bound_cells(ctx: &Context) -> impl Iterator<Item = (CellId, BelId)> + '_ {
    ctx.design
        .iter_alive_cells()
        .filter_map(|(cell, info)| info.bel.map(|bel| (cell, bel)))
}

/// The net that owns each routing node a placed cell's BEL pins claim. Two cells may
/// share a node (an xc7 shared mux) only if it carries one net. Otherwise the router
/// would later reject the pre-reservation.
pub(crate) struct PinOwnership {
    owners: FxHashMap<WireId, NetId>,
    lut: Option<LutPorts>,
}

impl PinOwnership {
    /// Claims of every cell already bound, such as packer-fixed BUFGs and IOs.
    pub(crate) fn of_bound_cells(ctx: &Context) -> Self {
        let mut ownership = Self {
            owners: FxHashMap::default(),
            lut: LutPorts::of(ctx),
        };
        for (cell, bel) in bound_cells(ctx) {
            ownership.record(ctx, cell, bel);
        }
        ownership
    }

    /// The owner of a canonical node wire.
    #[inline]
    pub(crate) fn owner(&self, node: WireId) -> Option<NetId> {
        self.owners.get(&node).copied()
    }

    fn accepts(&self, ctx: &Context, claims: &PinClaims, bel: BelId) -> bool {
        claims
            .nodes(ctx, bel)
            .all(|(node, net)| self.owner(node).is_none_or(|owner| owner == net))
    }

    /// Call after a successful `bind_bel`.
    fn record(&mut self, ctx: &Context, cell: CellId, bel: BelId) {
        self.owners
            .extend(PinClaims::of(ctx, self.lut.as_ref(), cell).nodes(ctx, bel));
    }

    pub(super) fn record_all(&mut self, ctx: &Context, bound: &[(CellId, BelId)]) {
        for &(cell, bel) in bound {
            self.record(ctx, cell, bel);
        }
    }
}

/// A cluster root (or a lone cell) and its constrained children, each with its pin
/// claims. Built once per movable cell and reused for every BEL candidate.
pub(super) struct ClusterShape {
    root_claims: PinClaims,
    children: Vec<(ChildConstraint, PinClaims)>,
}

impl ClusterShape {
    pub(super) fn of(ctx: &Context, root: CellId) -> Self {
        let lut = LutPorts::of(ctx);
        let children = cluster_children(ctx, root).into_iter().map(|child| {
            let constraint = ChildConstraint::of(ctx, child);
            (constraint, PinClaims::of(ctx, lut.as_ref(), child))
        });
        Self {
            root_claims: PinClaims::of(ctx, lut.as_ref(), root),
            children: children.collect(),
        }
    }

    pub(super) fn has_children(&self) -> bool {
        !self.children.is_empty()
    }

    /// The BEL of each child with the root on `root_bel`. `None` when a slot is
    /// missing or taken.
    pub(super) fn child_bels(&self, ctx: &Context, root_bel: BelId) -> Option<Vec<BelId>> {
        let root_loc = ctx.bel(root_bel).loc();
        self.children
            .iter()
            .map(|(constraint, _)| constraint.free_bel(ctx, root_loc))
            .collect()
    }

    pub(super) fn claims_accepted(
        &self,
        ctx: &Context,
        ownership: &PinOwnership,
        root_bel: BelId,
        child_bels: &[BelId],
    ) -> bool {
        ownership.accepts(ctx, &self.root_claims, root_bel)
            && self
                .children
                .iter()
                .zip(child_bels)
                .all(|((_, claims), &bel)| ownership.accepts(ctx, claims, bel))
    }

    /// Whether the cluster can bind with its root on `root_bel` without a claim
    /// conflict. Call only when `root_bel` is available.
    pub(super) fn fits(&self, ctx: &Context, ownership: &PinOwnership, root_bel: BelId) -> bool {
        self.child_bels(ctx, root_bel)
            .is_some_and(|bels| self.claims_accepted(ctx, ownership, root_bel, &bels))
    }
}

/// Fails on the first pair of placed cells whose BEL pin wires claim the same
/// routing node for different nets.
pub(super) fn verify_shared_mux_legality(ctx: &Context) -> Result<(), PlacerError> {
    let lut = LutPorts::of(ctx);
    let mut seen: FxHashMap<WireId, (CellId, NetId)> = FxHashMap::default();
    for (cell, bel) in bound_cells(ctx) {
        for (node, net) in PinClaims::of(ctx, lut.as_ref(), cell).nodes(ctx, bel) {
            let &mut (owner, owned_net) = seen.entry(node).or_insert((cell, net));
            if owned_net != net {
                return Err(PlacerError::PlacementFailed(format!(
                    "Shared-mux conflict: {} and {} both claim node {node:?}",
                    describe_cell(ctx, cell),
                    describe_cell(ctx, owner),
                )));
            }
        }
    }
    Ok(())
}

fn describe_cell(ctx: &Context, cell_id: CellId) -> String {
    let cell = ctx.design.cell(cell_id);
    let name = ctx.name_of(cell.name);
    match cell.cluster {
        None => format!("cell {name}"),
        Some(root) if root == cell_id => format!("cell {name} (cluster root)"),
        Some(root) => format!(
            "cell {name} (cluster child of {}, {})",
            ctx.name_of(ctx.design.cell(root).name),
            ChildConstraint::of(ctx, cell_id),
        ),
    }
}

/// Fails unless every cluster child sits at its constrained offset from its root.
/// Run before `verify_shared_mux_legality`: a misplaced child usually surfaces
/// there too, and the cluster error names the cause.
pub(super) fn verify_cluster_placement(ctx: &Context) -> Result<(), PlacerError> {
    for (&root, cluster) in &ctx.design.clusters {
        let root_cell = ctx.design.cell(root);
        let root_name = ctx.name_of(root_cell.name);
        let Some(root_bel) = root_cell.bel else {
            return Err(PlacerError::PlacementFailed(format!(
                "Cluster root {root_name} is not bound to any BEL",
            )));
        };
        let root_loc = ctx.bel(root_bel).loc();

        for &child_id in &cluster.constr_children {
            let child = ctx.design.cell(child_id);
            let child_name = ctx.name_of(child.name);
            let Some(child_bel) = child.bel else {
                return Err(PlacerError::PlacementFailed(format!(
                    "Cluster child {child_name} (root {root_name}) is not bound to any BEL",
                )));
            };
            let at = ctx.bel(child_bel).loc();
            let constraint = ChildConstraint::of(ctx, child_id);
            let want = constraint.target_loc(root_loc);
            if at != want {
                return Err(PlacerError::PlacementFailed(format!(
                    "Cluster constraint violated: child {child_name} of root {root_name} is at \
                     {at} but should be at {want} (root at {root_loc}, {constraint})",
                )));
            }
        }
    }
    Ok(())
}
