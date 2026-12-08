//! Post-route checks: validate every routed net against the cell netlist, find
//! wires that more than one net claims, and diagnose a net no search can route.

use crate::chipdb::{ChipDb, PipId, WireId};
use crate::context::{Context, Net, PinWireFault};
use crate::netlist::{CellId, NetId};
use rustc_hash::{FxHashMap, FxHashSet};

use super::search::astar::AStarExit;
use super::search::query::{astar_route_with_trace, MazeQuery};

/// [`validate_nets`] over every net with a driver and a user.
pub fn validate_all_routed(ctx: &Context) -> Result<(), super::RouterError> {
    validate_nets(ctx, &super::net::collect_routable_nets(ctx))
}

/// Checks that the tree of each of `nets` with a driver and a user is bound to it, lists
/// each pip under the wire it drives, holds every pip the context binds to the net and no
/// second driver of a wire, reaches every sink from the driver through parent PIPs without
/// cycles, and shares no wire or PIP with another of `nets`. Collects all failures (a few
/// examples per category) into one
/// [`RouterError::ValidationFailed`](super::RouterError::ValidationFailed) rather than stopping at the first.
pub fn validate_nets(ctx: &Context, nets: &[NetId]) -> Result<(), super::RouterError> {
    const MAX_EXAMPLES: usize = 10;

    struct Bucket {
        total: usize,
        examples: Vec<String>,
    }

    impl Bucket {
        fn new() -> Self {
            Self {
                total: 0,
                examples: Vec::new(),
            }
        }

        fn add(&mut self, msg: impl FnOnce() -> String) {
            self.total += 1;
            if self.examples.len() < MAX_EXAMPLES {
                self.examples.push(msg());
            }
        }

        fn append(&self, out: &mut String, label: &str) {
            if self.total == 0 {
                return;
            }
            out.push_str(&format!("  {} ({} total", label, self.total));
            if self.total > self.examples.len() {
                out.push_str(&format!(", showing first {})\n", self.examples.len()));
            } else {
                out.push_str(")\n");
            }
            for ex in &self.examples {
                out.push_str("    - ");
                out.push_str(ex);
                out.push('\n');
            }
        }
    }

    let mut source_not_in_tree = Bucket::new();
    let mut unplaced_driver = Bucket::new();
    let mut unplaced_user = Bucket::new();
    let mut missing_source_wire = Bucket::new();
    let mut missing_sink_wire = Bucket::new();
    let mut sink_not_in_tree = Bucket::new();
    let mut disconnected_sink = Bucket::new();
    let mut wire_conflict = Bucket::new();
    let mut pip_conflict = Bucket::new();
    let mut wire_binding_mismatch = Bucket::new();
    let mut pip_binding_mismatch = Bucket::new();
    let mut unavailable_pip = Bucket::new();
    let mut prohibited_wire = Bucket::new();
    let mut pip_drives_another_wire = Bucket::new();
    let mut unlisted_bound_pip = Bucket::new();
    let mut wire_driven_twice = Bucket::new();

    let mut wire_claims: FxHashMap<WireId, Vec<NetId>> = FxHashMap::default();
    let mut pip_claims: FxHashMap<PipId, Vec<NetId>> = FxHashMap::default();

    let chipdb = ctx.chipdb();

    for &net_idx in nets {
        let net = ctx.net(net_idx);
        if !net.is_alive() || !net.has_driver() || net.num_users() == 0 {
            continue;
        }

        let net_name = ctx.name_of(net.name_id()).to_owned();

        for (&wire, pm) in net.wires() {
            wire_claims.entry(wire).or_default().push(net_idx);
            if ctx.is_wire_prohibited(wire) {
                let wn = chipdb.wire_name(wire).to_owned();
                prohibited_wire
                    .add(|| format!("net '{}' binds prohibited wire {} ({})", net_name, wn, wire));
            }
            match ctx.wire_binding(wire) {
                Some((owner, _)) if owner == net_idx => {}
                Some((owner, _)) => {
                    let other = ctx.name_of(ctx.net(owner).name_id()).to_owned();
                    let wn = chipdb.wire_name(wire).to_owned();
                    wire_binding_mismatch.add(|| {
                        format!(
                            "net '{}' lists wire {} ({}) but wire is bound to net '{}'",
                            net_name, wn, wire, other,
                        )
                    });
                }
                None => {
                    let wn = chipdb.wire_name(wire).to_owned();
                    wire_binding_mismatch.add(|| {
                        format!(
                            "net '{}' lists wire {} ({}) but wire is unbound",
                            net_name, wn, wire,
                        )
                    });
                }
            }
            if let Some(pip) = pm.pip {
                pip_claims.entry(pip).or_default().push(net_idx);
                let driven = chipdb.pip_dst_wire(pip);
                if driven != wire {
                    let (wn, dn) = (chipdb.wire_name(wire), chipdb.wire_name(driven));
                    pip_drives_another_wire.add(|| {
                        format!(
                            "net '{}' lists wire {} ({}) through pip {}, which drives wire {} ({})",
                            net_name, wn, wire, pip, dn, driven,
                        )
                    });
                }
                if !ctx.check_pip_avail(pip) {
                    unavailable_pip
                        .add(|| format!("net '{}' uses unavailable pip {}", net_name, pip));
                }
                match ctx.pip_binding(pip) {
                    Some((owner, _)) if owner == net_idx => {}
                    Some((owner, _)) => {
                        let other = ctx.name_of(ctx.net(owner).name_id()).to_owned();
                        pip_binding_mismatch.add(|| {
                            format!(
                                "net '{}' lists pip {} but pip is bound to net '{}'",
                                net_name, pip, other,
                            )
                        });
                    }
                    None => {
                        pip_binding_mismatch.add(|| {
                            format!("net '{}' lists pip {} but pip is unbound", net_name, pip,)
                        });
                    }
                }
            }
        }

        let driver = net
            .driver_cell_port()
            .expect("has_driver already checked above");
        let driver_cell = ctx.cell(driver.cell);
        let source_wire = match ctx.cell_pin_wire(driver) {
            Ok(wire) => wire,
            Err(PinWireFault::Unplaced) => {
                let cell_name = driver_cell.name().to_owned();
                let port_name = ctx.name_of(driver.port).to_owned();
                unplaced_driver.add(|| {
                    format!(
                        "net '{}': driver cell '{}' pin '{}' is not placed",
                        net_name, cell_name, port_name,
                    )
                });
                continue;
            }
            Err(PinWireFault::NoWire) => {
                let bel_name = placement_name(ctx, driver.cell);
                let port_name = ctx.name_of(driver.port).to_owned();
                missing_source_wire.add(|| {
                    format!(
                        "net '{}': driver BEL '{}' has no wire for pin '{}'",
                        net_name, bel_name, port_name,
                    )
                });
                continue;
            }
        };
        // Wires are canonical: a node is in the tree under exactly one id.
        let source_in_tree = net.wires().contains_key(&source_wire);
        if !source_in_tree {
            let sn = chipdb.wire_name(source_wire).to_owned();
            let wires_len = net.wires().len();
            source_not_in_tree.add(|| {
                format!(
                    "net '{}': source wire {} ({}) not present in routing tree (tree has {} wires)",
                    net_name, sn, source_wire, wires_len,
                )
            });
        }

        for user in net.users() {
            if !user.is_valid() {
                continue;
            }
            let user_cell = ctx.cell(user.cell);
            let sink_wire = match ctx.cell_pin_wire(*user) {
                Ok(wire) => wire,
                Err(PinWireFault::Unplaced) => {
                    let cell_name = user_cell.name().to_owned();
                    let port_name = ctx.name_of(user.port).to_owned();
                    unplaced_user.add(|| {
                        format!(
                            "net '{}': user cell '{}' pin '{}' is not placed",
                            net_name, cell_name, port_name,
                        )
                    });
                    continue;
                }
                Err(PinWireFault::NoWire) => {
                    let bel_name = placement_name(ctx, user.cell);
                    let port_name = ctx.name_of(user.port).to_owned();
                    missing_sink_wire.add(|| {
                        format!(
                            "net '{}': user BEL '{}' has no wire for pin '{}'",
                            net_name, bel_name, port_name,
                        )
                    });
                    continue;
                }
            };
            let sink_in_tree = net.wires().contains_key(&sink_wire);
            if !sink_in_tree {
                let sn = chipdb.wire_name(sink_wire).to_owned();
                let cell_name = user_cell.name().to_owned();
                let port_name = ctx.name_of(user.port).to_owned();
                sink_not_in_tree.add(|| {
                    format!(
                        "net '{}': sink wire {} ({}) for cell '{}' pin '{}' not in routing tree",
                        net_name, sn, sink_wire, cell_name, port_name,
                    )
                });
                continue;
            }

            let source_const_value = chipdb.wire_info(source_wire).const_value;
            let mut cur = sink_wire;
            let mut seen: FxHashSet<WireId> = FxHashSet::default();
            let mut reached_source = false;
            let mut cause = "reached a wire with no parent pip";
            loop {
                if cur == source_wire {
                    reached_source = true;
                    break;
                }
                if is_tied_const_anchor(chipdb, &net, cur, source_const_value) {
                    reached_source = true;
                    break;
                }
                if !seen.insert(cur) {
                    cause = "cycle detected in parent-pip chain";
                    break;
                }
                let Some(pm) = net.wires().get(&cur) else {
                    cause = "parent chain left the routing tree";
                    break;
                };
                let Some(parent_pip) = pm.pip else {
                    cause = "reached a wire with no parent pip before hitting the source";
                    break;
                };
                cur = chipdb.pip_src_wire(parent_pip);
            }
            if !reached_source {
                let sn = chipdb.wire_name(sink_wire).to_owned();
                let cell_name = user_cell.name().to_owned();
                let port_name = ctx.name_of(user.port).to_owned();
                let cause = cause.to_owned();
                disconnected_sink.add(|| format!(
                    "net '{}': sink wire {} ({}) for cell '{}' pin '{}' not connected to source ({})",
                    net_name, sn, sink_wire, cell_name, port_name, cause,
                ));
            }
        }
    }

    let checked: FxHashSet<NetId> = nets.iter().copied().collect();
    let mut drivers: FxHashMap<(NetId, WireId), Vec<PipId>> = FxHashMap::default();
    for (pip, net_idx, _) in ctx.bound_pips() {
        if !checked.contains(&net_idx) {
            continue;
        }
        let wire = chipdb.pip_dst_wire(pip);
        drivers.entry((net_idx, wire)).or_default().push(pip);
        let listed = ctx.net(net_idx).wires().get(&wire).and_then(|pm| pm.pip);
        if listed != Some(pip) {
            let net_name = ctx.name_of(ctx.net(net_idx).name_id()).to_owned();
            let wn = chipdb.wire_name(wire).to_owned();
            unlisted_bound_pip.add(|| {
                format!(
                    "net '{}' binds pip {} into wire {} ({}), but its tree lists {:?} there",
                    net_name, pip, wn, wire, listed,
                )
            });
        }
    }
    for ((net_idx, wire), pips) in &drivers {
        if pips.len() <= 1 {
            continue;
        }
        let net_name = ctx.name_of(ctx.net(*net_idx).name_id()).to_owned();
        let wn = chipdb.wire_name(*wire).to_owned();
        wire_driven_twice.add(|| {
            format!(
                "net '{}' binds {} pips that drive wire {} ({}): {:?}",
                net_name,
                pips.len(),
                wn,
                wire,
                pips,
            )
        });
    }

    for (&wire, owners) in &wire_claims {
        if owners.len() <= 1 {
            continue;
        }
        let wn = chipdb.wire_name(wire).to_owned();
        let sample: Vec<String> = owners
            .iter()
            .take(3)
            .map(|&n| ctx.name_of(ctx.net(n).name_id()).to_owned())
            .collect();
        let more = if owners.len() > sample.len() {
            ", ..."
        } else {
            ""
        };
        wire_conflict.add(|| {
            format!(
                "wire {} ({}) claimed by {} nets: {}{}",
                wn,
                wire,
                owners.len(),
                sample.join(", "),
                more,
            )
        });
    }
    for (&pip, owners) in &pip_claims {
        if owners.len() <= 1 {
            continue;
        }
        let sample: Vec<String> = owners
            .iter()
            .take(3)
            .map(|&n| ctx.name_of(ctx.net(n).name_id()).to_owned())
            .collect();
        let more = if owners.len() > sample.len() {
            ", ..."
        } else {
            ""
        };
        pip_conflict.add(|| {
            format!(
                "pip {} claimed by {} nets: {}{}",
                pip,
                owners.len(),
                sample.join(", "),
                more,
            )
        });
    }

    let total = source_not_in_tree.total
        + unplaced_driver.total
        + unplaced_user.total
        + missing_source_wire.total
        + missing_sink_wire.total
        + sink_not_in_tree.total
        + disconnected_sink.total
        + wire_conflict.total
        + pip_conflict.total
        + wire_binding_mismatch.total
        + pip_binding_mismatch.total
        + unavailable_pip.total
        + prohibited_wire.total
        + pip_drives_another_wire.total
        + unlisted_bound_pip.total
        + wire_driven_twice.total;
    if total == 0 {
        return Ok(());
    }

    let mut out = format!("Routing validation failed ({} issues):\n", total);
    unplaced_driver.append(&mut out, "nets with unplaced driver cell");
    unplaced_user.append(&mut out, "nets with unplaced user cell");
    missing_source_wire.append(&mut out, "driver BEL pins with no wire");
    missing_sink_wire.append(&mut out, "user BEL pins with no wire");
    source_not_in_tree.append(
        &mut out,
        "nets whose source wire is not in the routing tree",
    );
    sink_not_in_tree.append(&mut out, "sink wires missing from the routing tree");
    disconnected_sink.append(&mut out, "sinks not connected back to the source");
    wire_conflict.append(&mut out, "wires claimed by more than one net");
    pip_conflict.append(&mut out, "pips claimed by more than one net");
    wire_binding_mismatch.append(
        &mut out,
        "wires listed in a net but not bound to it in the context",
    );
    pip_binding_mismatch.append(
        &mut out,
        "pips listed in a net but not bound to it in the context",
    );
    unavailable_pip.append(
        &mut out,
        "pips the arch makes unavailable in the current placement",
    );
    prohibited_wire.append(&mut out, "wires a PCF prohibits");

    pip_drives_another_wire.append(&mut out, "listed pips that drive another wire");
    unlisted_bound_pip.append(
        &mut out,
        "pips bound to a net in the context but not listed in its tree",
    );
    wire_driven_twice.append(&mut out, "wires a net drives through two pips");

    Err(super::RouterError::ValidationFailed(out))
}

/// A constant net's chain may end at any tile's tied wire with the same
/// `const_value`, not only the driver's; see `find_local_const_pip`.
fn is_tied_const_anchor(chipdb: &ChipDb, net: &Net<'_>, wire: WireId, const_value: i32) -> bool {
    const_value != 0
        && chipdb.wire_info(wire).const_value == const_value
        && net.wires().contains_key(&wire)
}

fn placement_name(ctx: &Context, cell: CellId) -> String {
    let view = ctx.cell(cell);
    match view.bel() {
        Some(bel) => bel.name().to_owned(),
        None => {
            assert!(
                ctx.design.cell(cell).plug().is_some(),
                "only a placed cell reaches a pin wire lookup's result"
            );
            format!("region plug {}", view.name())
        }
    }
}

/// Prints to stderr, per driver-sink pair, an unpenalized unbounded A* attempt and,
/// on failure, how far it explored. Returns the number of unreachable sinks.
pub fn diagnose_unroutable_net(
    ctx: &Context,
    net_idx: NetId,
    visit_budget: Option<usize>,
) -> usize {
    let net = ctx.net(net_idx);
    let net_name = ctx.name_of(net.name_id()).to_owned();
    eprintln!("=== diagnose_unroutable_net('{}') ===", net_name);

    let Some(driver_pin) = net.driver_cell_port() else {
        eprintln!("  no driver; aborting");
        return 0;
    };
    let driver_cell = ctx.cell(driver_pin.cell);
    let src_wire = match ctx.cell_pin_wire(driver_pin) {
        Ok(wire) => wire,
        Err(PinWireFault::Unplaced) => {
            eprintln!("  driver cell '{}' unplaced; aborting", driver_cell.name());
            return 0;
        }
        Err(PinWireFault::NoWire) => {
            eprintln!(
                "  driver BEL '{}' has no wire for pin '{}'; aborting",
                placement_name(ctx, driver_pin.cell),
                ctx.name_of(driver_pin.port)
            );
            return 0;
        }
    };
    let chipdb = ctx.chipdb();
    let (sx, sy) = chipdb.tile_xy(src_wire.tile());
    let mut src_downhill = 0usize;
    chipdb.pips_downhill_cb(src_wire, |_| src_downhill += 1);
    eprintln!(
        "  driver: cell='{}' port='{}' bel='{}' wire='{}' ({}) at ({},{}); pips_downhill={}",
        driver_cell.name(),
        ctx.name_of(driver_pin.port),
        placement_name(ctx, driver_pin.cell),
        chipdb.wire_name(src_wire),
        src_wire,
        sx,
        sy,
        src_downhill,
    );

    let mut src_set = rustc_hash::FxHashSet::default();
    src_set.insert(src_wire);
    let empty_penalty: FxHashMap<WireId, crate::common::DelayT> = FxHashMap::default();

    let mut failed = 0usize;
    for (ui, user) in net.users().iter().enumerate() {
        if !user.is_valid() {
            continue;
        }
        let user_cell = ctx.cell(user.cell);
        let dst_wire = match ctx.cell_pin_wire(*user) {
            Ok(wire) => wire,
            Err(PinWireFault::Unplaced) => {
                eprintln!(
                    "  user[{}]: cell '{}' unplaced; skipping",
                    ui,
                    user_cell.name()
                );
                failed += 1;
                continue;
            }
            Err(PinWireFault::NoWire) => {
                eprintln!(
                    "  user[{}]: BEL '{}' pin '{}' has no wire; skipping",
                    ui,
                    placement_name(ctx, user.cell),
                    ctx.name_of(user.port)
                );
                failed += 1;
                continue;
            }
        };
        let (dx, dy) = chipdb.tile_xy(dst_wire.tile());
        let manhattan = (dx - sx).abs() + (dy - sy).abs();
        let mut dst_uphill = 0usize;
        chipdb.pips_uphill_cb(dst_wire, |_| dst_uphill += 1);
        eprintln!(
            "  user[{}]: cell='{}' port='{}' bel='{}' wire='{}' ({}) at ({},{}); manhattan={}; pips_uphill={}",
            ui,
            user_cell.name(),
            ctx.name_of(user.port),
            placement_name(ctx, user.cell),
            chipdb.wire_name(dst_wire),
            dst_wire,
            dx,
            dy,
            manhattan,
            dst_uphill,
        );

        let (path, trace) = astar_route_with_trace(
            ctx,
            &MazeQuery {
                net: net_idx,
                src_wires: &src_set,
                dst_wire,
                wire_penalty: &empty_penalty,
                bbox: None,
                lookahead: None,
                visit_limit: visit_budget,
            },
        );
        let outcome = match (path.as_ref(), trace.exit) {
            (Some(p), AStarExit::Reached) => format!(
                "REACHED ({} pips, cost={}, visits={}/{})",
                p.len(),
                trace.best_score,
                trace.visit_count,
                trace.max_visits
            ),
            (None, AStarExit::HeapDrained) => format!(
                "UNREACHABLE (heap drained, visited {} wires after {} visits)",
                trace.visited.len(),
                trace.visit_count
            ),
            (None, AStarExit::VisitLimit) => format!(
                "VISIT_LIMIT (budget {} hit, visited {} wires)",
                trace.max_visits,
                trace.visited.len()
            ),
            (_, e) => format!("UNEXPECTED exit={:?}", e),
        };
        eprintln!("    A*: {}", outcome);

        if path.is_none() {
            failed += 1;
            let mut min_x = i32::MAX;
            let mut max_x = i32::MIN;
            let mut min_y = i32::MAX;
            let mut max_y = i32::MIN;
            let mut closest_dist = i32::MAX;
            let mut closest_wire: Option<WireId> = None;
            for &w in trace.visited.keys() {
                let (wx, wy) = chipdb.tile_xy(w.tile());
                min_x = min_x.min(wx);
                max_x = max_x.max(wx);
                min_y = min_y.min(wy);
                max_y = max_y.max(wy);
                let d = (wx - dx).abs() + (wy - dy).abs();
                if d < closest_dist {
                    closest_dist = d;
                    closest_wire = Some(w);
                }
            }
            if trace.visited.is_empty() {
                eprintln!("    explored: 0 wires (seed already visited set only)");
            } else {
                eprintln!(
                    "    explored bbox: x=[{}..{}] y=[{}..{}] ({} wires)",
                    min_x,
                    max_x,
                    min_y,
                    max_y,
                    trace.visited.len()
                );
                if let Some(cw) = closest_wire {
                    let (cx, cy) = chipdb.tile_xy(cw.tile());
                    eprintln!(
                        "    closest reached: '{}' ({}) at ({},{}), manhattan={} from dst",
                        chipdb.wire_name(cw),
                        cw,
                        cx,
                        cy,
                        closest_dist,
                    );
                }
            }
        }
    }
    failed
}

pub fn find_congested_wires(ctx: &Context) -> Vec<WireId> {
    let mut wire_usage: FxHashMap<WireId, u32> = FxHashMap::default();

    for net_idx in ctx.design.iter_net_indices() {
        let net = ctx.net(net_idx);
        if !net.is_alive() {
            continue;
        }
        for &wire in net.wires().keys() {
            *wire_usage.entry(wire).or_default() += 1;
        }
    }

    wire_usage
        .into_iter()
        .filter(|&(_, count)| count > 1)
        .map(|(wire, _)| wire)
        .collect()
}
