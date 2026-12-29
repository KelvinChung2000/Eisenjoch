//! Packing for FABulous CGRA fabrics. Yosys names the one bit of a 1-bit port
//! `P`, but the chipdb names every bit of a bus BEL pin `P[i]`, so a `WIDTH=1`
//! cell on a bus BEL takes `P[0]`. A pin driven only by other BELs of the tile
//! needs its driver in the cell's macro, which the chipdb packing rules build.

use super::helpers::{join_cluster, rename_connected_port, start_cluster, ClusterOffset};
use super::rules::{load_rules_from_extra_data, CellTypePort, PackingRule};
use super::tagger::CellTagger;
use super::PackerError;
use crate::chipdb::BelPinFlagPod;
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::{CellId, NetId};

/// Rename each cell port `P` to `P[0]` where the BELs of the cell's type have
/// no pin `P` but have pin `P[0]`. Needs the BEL buckets populated.
pub fn index_single_bit_ports(ctx: &mut Context) {
    let renames = single_bit_port_renames(ctx);
    for (cell, port, indexed) in renames {
        rename_connected_port(ctx, cell, port, indexed);
    }
}

fn single_bit_port_renames(ctx: &Context) -> Vec<(CellId, IdString, IdString)> {
    ctx.design
        .iter_alive_cells()
        .flat_map(|(cell, info)| {
            let bel = ctx
                .bels_valid_for_cell_type(info.cell_type)
                .first()
                .copied();
            bel.into_iter().flat_map(move |bel| {
                info.ports().keys().filter_map(move |&port| {
                    let has_pin = |pin: IdString| ctx.bel(bel).pin_wire(pin).is_some();
                    let indexed = ctx.id(&format!("{}[0]", ctx.name_of(port)));
                    (!has_pin(port) && has_pin(indexed)).then_some((cell, port, indexed))
                })
            })
        })
        .collect()
}

/// Cluster each net's user with its driver as the chipdb's packing rules ask.
/// The FABulous generator writes `rel_z = driver.z - user.z`, so the user is the
/// macro base and the driver joins at the rule's offset from it. Returns the
/// number of drivers joined.
pub fn constrain_macros(ctx: &mut Context) -> usize {
    let rules = load_rules_from_extra_data(ctx);
    let tagger = CellTagger::new(ctx);
    let mut joined = 0;
    for rule in &rules {
        for (user, driver) in rule_matches(ctx, rule) {
            if tagger.may_pack(ctx, user, driver) && join_macro(ctx, user, driver, rule) {
                joined += 1;
            }
        }
    }
    joined
}

/// The `(user, driver)` pairs `rule` joins. A driver with other users joins only
/// a user whose pin is INTERNAL: its macro slot may reach no other user, while
/// an unclustered driver can take a slot that reaches every one.
fn rule_matches(ctx: &Context, rule: &PackingRule) -> Vec<(CellId, CellId)> {
    let internal = is_internal_pin(ctx, rule.user);
    ctx.design
        .iter_alive_nets()
        .filter_map(|(net, info)| {
            let driver = info.driver()?;
            rule.driver
                .matches(ctx, driver)
                .then_some((net, driver.cell))
        })
        .flat_map(|(net, driver)| {
            let users: Vec<_> = ctx.net(net).connected_users().collect();
            let sole = users.len() == 1;
            users
                .into_iter()
                .filter(move |user| {
                    (sole || internal) && user.cell != driver && rule.user.matches(ctx, *user)
                })
                .map(move |user| (user.cell, driver))
        })
        .collect()
}

fn is_internal_pin(ctx: &Context, pin: CellTypePort) -> bool {
    let chipdb = ctx.chipdb();
    let Some(&bel) = ctx.bels_valid_for_cell_type(pin.cell_type).first() else {
        return false;
    };
    let name = ctx.name_of(pin.port);
    chipdb
        .fabulous_bel_extra(bel)
        .pin_flags
        .get()
        .iter()
        .any(|flag| {
            let (id, flags) = (flag.pin, flag.flags);
            flags == BelPinFlagPod::FLAG_INTERNAL && chipdb.constid_str(id) == Some(name)
        })
}

fn join_macro(ctx: &mut Context, base: CellId, new: CellId, rule: &PackingRule) -> bool {
    if ctx.design.cell(new).cluster.is_some() {
        return false;
    }
    let root = ctx.design.cell(base).cluster.unwrap_or_else(|| {
        let pins_root = rule.is_absolute && rule.is_base_rule;
        let z = if pins_root { rule.base_z } else { 0 };
        start_cluster(ctx, base, z, rule.is_absolute);
        base
    });
    let offset = child_offset(ctx, base, root, rule);
    if macro_offsets(ctx, root).any(|taken| taken == offset) {
        return false;
    }
    join_cluster(ctx, root, new, offset);
    true
}

fn cell_offset(ctx: &Context, cell: CellId, root: CellId) -> ClusterOffset {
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

fn child_offset(ctx: &Context, base: CellId, root: CellId, rule: &PackingRule) -> ClusterOffset {
    let base = cell_offset(ctx, base, root);
    match rule.is_absolute {
        true => ClusterOffset {
            x: rule.rel_x,
            y: rule.rel_y,
            z: rule.rel_z,
            abs_z: true,
        },
        false => ClusterOffset {
            x: base.x + rule.rel_x,
            y: base.y + rule.rel_y,
            z: base.z + rule.rel_z,
            abs_z: base.abs_z,
        },
    }
}

fn macro_offsets(ctx: &Context, root: CellId) -> impl Iterator<Item = ClusterOffset> + '_ {
    let children = ctx.design.clusters[&root].constr_children.iter().copied();
    std::iter::once(root)
        .chain(children)
        .map(move |cell| cell_offset(ctx, cell, root))
}

/// Errors on the first port of a placeable cell that shares a net with another
/// cell but has no pin on the BELs of the cell's type.
pub fn check_bel_pins(ctx: &Context) -> Result<(), PackerError> {
    for (cell, info) in ctx.design.iter_alive_cells() {
        let Some(&bel) = ctx.bels_valid_for_cell_type(info.cell_type).first() else {
            continue;
        };
        let missing = info.ports().iter().find(|(&port, data)| {
            data.net()
                .is_some_and(|net| net_reaches_another_cell(ctx, net, cell))
                && ctx.bel(bel).pin_wire(port).is_none()
        });
        if let Some((&port, _)) = missing {
            return Err(PackerError::MissingBelPin {
                cell: ctx.cell(cell).name().to_owned(),
                port: ctx.name_of(port).to_owned(),
                bel_type: ctx.chipdb().bel_type(bel).to_owned(),
            });
        }
    }
    Ok(())
}

fn net_reaches_another_cell(ctx: &Context, net: NetId, cell: CellId) -> bool {
    let net = ctx.net(net);
    net.driver()
        .into_iter()
        .chain(net.connected_users())
        .any(|end| end.cell != cell)
}
