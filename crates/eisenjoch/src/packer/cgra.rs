//! Packing for FABulous CGRA fabrics. Yosys names the one bit of a 1-bit port
//! `P`, but the chipdb names every bit of a bus BEL pin `P[i]`, so a `WIDTH=1`
//! cell on a bus BEL takes `P[0]`. A pin driven only by other BELs of the tile
//! needs its driver in the cell's macro, which the chipdb packing rules build.

use super::helpers::{connect_port, disconnect_port};
use super::rules::{load_rules_from_extra_data, CellTypePort, PackingRule};
use super::tagger::CellTagger;
use super::PackerError;
use crate::chipdb::BelPinFlagPod;
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::{CellId, Cluster, NetId};

/// Rename each cell port `P` to `P[0]` where the BELs of the cell's type have
/// no pin `P` but have pin `P[0]`. Needs the BEL buckets populated.
pub fn index_single_bit_ports(ctx: &mut Context) {
    let renames = single_bit_port_renames(ctx);
    for (cell, port, indexed) in renames {
        let net = ctx.design.cell(cell).port_net(port);
        disconnect_port(ctx, cell, port);
        ctx.design.cell_edit(cell).rename_port(port, indexed);
        if let Some(net) = net {
            connect_port(ctx, cell, indexed, net);
        }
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MacroOffset {
    x: i32,
    y: i32,
    z: i32,
    abs_z: bool,
}

/// Cluster each net's user with its driver as the chipdb's packing rules ask.
/// The FABulous generator writes `rel_z = driver.z - user.z`, so the user is the
/// macro base and the driver joins at the rule's offset from it. Returns the
/// number of drivers joined.
pub fn constrain_macros(ctx: &mut Context) -> usize {
    let rules = load_rules_from_extra_data(ctx);
    let mut tagger = CellTagger::new();
    tagger.tag_all(ctx);
    let mut joined = 0;
    for rule in &rules {
        for (user, driver) in rule_matches(ctx, rule) {
            if tagger.check_packing(ctx, user, driver).is_ok()
                && join_macro(ctx, user, driver, rule)
            {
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
    let has = |cell: CellId, port: IdString, want: CellTypePort| {
        ctx.design.cell(cell).cell_type == want.cell_type && port == want.port
    };
    let internal = is_internal_pin(ctx, rule.user);
    ctx.design
        .iter_alive_nets()
        .filter_map(|(_, net)| {
            let driver = net.driver()?;
            has(driver.cell, driver.port, rule.driver).then_some((net, driver.cell))
        })
        .flat_map(|(net, driver)| {
            let users: Vec<_> = net
                .users()
                .iter()
                .filter(|user| user.is_connected())
                .collect();
            let sole = users.len() == 1;
            users
                .into_iter()
                .filter(move |user| {
                    (sole || internal)
                        && user.cell != driver
                        && has(user.cell, user.port, rule.user)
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
    if ctx.design.cell(base).cluster.is_none() {
        let root_z = match rule.is_absolute && rule.is_base_rule {
            true => rule.base_z,
            false => 0,
        };
        ctx.design
            .cell_edit(base)
            .set_cluster(Some(base))
            .set_constraints(0, 0, root_z, rule.is_absolute);
        ctx.design.clusters.insert(base, Cluster::new(base));
    }
    let root = ctx
        .design
        .cell(base)
        .cluster
        .expect("the base heads or joins a macro");
    let offset = child_offset(ctx, base, root, rule);
    if macro_offsets(ctx, root).any(|taken| taken == offset) {
        return false;
    }
    ctx.design
        .cell_edit(new)
        .set_cluster(Some(root))
        .set_constraints(offset.x, offset.y, offset.z, offset.abs_z);
    let cluster = ctx
        .design
        .clusters
        .get_mut(&root)
        .expect("every macro root has a cluster entry");
    cluster.add_member(new);
    cluster.add_constrained_child(new);
    true
}

fn cell_offset(ctx: &Context, cell: CellId, root: CellId) -> MacroOffset {
    let info = ctx.design.cell(cell);
    let (x, y, z) = match (cell == root, info.constr_abs_z) {
        (true, false) => (0, 0, 0),
        (true, true) => (0, 0, info.constr_z),
        (false, _) => (info.constr_x, info.constr_y, info.constr_z),
    };
    MacroOffset {
        x,
        y,
        z,
        abs_z: info.constr_abs_z,
    }
}

fn child_offset(ctx: &Context, base: CellId, root: CellId, rule: &PackingRule) -> MacroOffset {
    let base = cell_offset(ctx, base, root);
    match rule.is_absolute {
        true => MacroOffset {
            x: rule.rel_x,
            y: rule.rel_y,
            z: rule.rel_z,
            abs_z: true,
        },
        false => MacroOffset {
            x: base.x + rule.rel_x,
            y: base.y + rule.rel_y,
            z: base.z + rule.rel_z,
            abs_z: base.abs_z,
        },
    }
}

fn macro_offsets(ctx: &Context, root: CellId) -> impl Iterator<Item = MacroOffset> + '_ {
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
                cell: ctx.name_of(info.name).to_owned(),
                port: ctx.name_of(port).to_owned(),
                bel_type: ctx.chipdb().bel_type(bel).to_owned(),
            });
        }
    }
    Ok(())
}

fn net_reaches_another_cell(ctx: &Context, net: NetId, cell: CellId) -> bool {
    let net = ctx.design.net(net);
    let driver = net.driver().map(|driver| driver.cell);
    let users = net.users().iter().filter(|user| user.is_connected());
    driver
        .into_iter()
        .chain(users.map(|user| user.cell))
        .any(|end| end != cell)
}
