use crate::common::IdString;
use crate::context::Context;
use crate::netlist::{CellId, Cluster, NetId, PortType};
use crate::packer::rules::PackingRule;

/// A no-op when the port is unconnected or missing.
pub fn disconnect_port(ctx: &mut Context, cell: CellId, port: IdString) {
    let info = ctx.design.cell(cell);
    let Some(net) = info.port_net(port) else {
        return;
    };
    let user = info.port_user_idx(port);
    let mut net = ctx.design.net_edit(net);
    match user {
        Some(user) => net.disconnect_user(user as usize),
        None => net.clear_driver(),
    };
    ctx.design.cell_edit(cell).set_port_net(port, None, None);
}

/// Outputs and inouts drive the net; any other port joins its users.
pub fn connect_port(ctx: &mut Context, cell: CellId, port: IdString, net: NetId) {
    let drives = matches!(
        ctx.design.cell(cell).port_type(port),
        Some(PortType::Out | PortType::InOut)
    );
    let user = if drives {
        ctx.design.net_edit(net).set_driver(cell, port);
        None
    } else {
        Some(ctx.design.net_edit(net).add_user(cell, port))
    };
    ctx.design
        .cell_edit(cell)
        .set_port_net(port, Some(net), user);
}

/// Rename `port` to `renamed`, whose net then names the new port.
pub(crate) fn rename_connected_port(
    ctx: &mut Context,
    cell: CellId,
    port: IdString,
    renamed: IdString,
) {
    let net = ctx.design.cell(cell).port_net(port);
    disconnect_port(ctx, cell, port);
    ctx.design.cell_edit(cell).rename_port(port, renamed);
    if let Some(net) = net {
        connect_port(ctx, cell, renamed, net);
    }
}

/// A cell's place in its cluster: tiles from the root, and a slot from the root's or, under
/// `abs_z`, in the tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct ClusterOffset {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub abs_z: bool,
}

/// Make the unclustered `root` the root of a cluster of one.
pub(super) fn start_cluster(ctx: &mut Context, root: CellId, z: i32, abs_z: bool) {
    ctx.design
        .cell_edit(root)
        .set_cluster(Some(root))
        .set_constraints(0, 0, z, abs_z);
    ctx.design.clusters.insert(root, Cluster::new(root));
}

/// Add the unclustered `child` to the cluster that `root` started.
pub(super) fn join_cluster(ctx: &mut Context, root: CellId, child: CellId, offset: ClusterOffset) {
    ctx.design
        .cell_edit(child)
        .set_cluster(Some(root))
        .set_constraints(offset.x, offset.y, offset.z, offset.abs_z);
    let cluster = ctx
        .design
        .clusters
        .get_mut(&root)
        .expect("start_cluster registers every root");
    cluster.add_member(child);
    cluster.add_constrained_child(child);
}

/// Take `cell` out of its cluster. A root may leave only when it has no children.
pub(super) fn leave_cluster(ctx: &mut Context, cell: CellId) {
    let root = ctx.design.cell(cell).cluster;
    let root = root.expect("only a cell of a cluster leaves one");
    let clusters = &mut ctx.design.clusters;
    if root == cell {
        let cluster = clusters.remove(&root);
        let children = cluster.map_or(0, |cluster| cluster.constr_children.len());
        assert_eq!(children, 0, "a root leaves after its children");
    } else {
        let cluster = clusters
            .get_mut(&root)
            .expect("start_cluster registers every root");
        cluster.members.retain(|&member| member != cell);
        cluster.constr_children.retain(|&child| child != cell);
    }
    ctx.design
        .cell_edit(cell)
        .set_cluster(None)
        .set_constraints(0, 0, 0, false);
}

/// Where `cell`, a member of the cluster of `root`, sits.
fn member_offset(ctx: &Context, cell: CellId, root: CellId) -> ClusterOffset {
    let info = ctx.design.cell(cell);
    let (x, y, z) = match (cell == root, info.constr_abs_z) {
        (true, false) => (0, 0, 0),
        (true, true) => (0, 0, info.constr_z),
        (false, _) => (info.constr_x, info.constr_y, info.constr_z),
    };
    ClusterOffset {
        x,
        y,
        z,
        abs_z: info.constr_abs_z,
    }
}

/// Where the root of a cluster and each of its constrained children sit.
pub(super) fn member_offsets(
    ctx: &Context,
    root: CellId,
) -> impl Iterator<Item = ClusterOffset> + '_ {
    let children = ctx.design.clusters[&root].constr_children.iter().copied();
    std::iter::once(root)
        .chain(children)
        .map(move |cell| member_offset(ctx, cell, root))
}

/// Where `rule` puts the cell that joins `base`, a member of the cluster of `root`. A relative
/// rule counts from `base`, which need not be the root.
pub(super) fn rule_offset(
    ctx: &Context,
    base: CellId,
    root: CellId,
    rule: &PackingRule,
) -> ClusterOffset {
    if rule.is_absolute {
        return ClusterOffset {
            x: rule.rel_x,
            y: rule.rel_y,
            z: rule.rel_z,
            abs_z: true,
        };
    }
    let base = member_offset(ctx, base, root);
    ClusterOffset {
        x: base.x + rule.rel_x,
        y: base.y + rule.rel_y,
        z: base.z + rule.rel_z,
        abs_z: base.abs_z,
    }
}
