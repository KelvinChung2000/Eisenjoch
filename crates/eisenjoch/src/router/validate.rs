//! Post-route checks of every routed net against the cell netlist and the context's bindings.

use crate::chipdb::{ChipDb, PipId, WireId};
use crate::common::PlaceStrength;
use crate::context::{Context, Net, PinWireFault};
use crate::netlist::{CellId, CellPin, NetId};
use rustc_hash::{FxHashMap, FxHashSet};
use std::collections::BTreeMap;

use super::net::collect_routable_nets;
use super::RouterError;

/// [`validate_nets`] over every net with a driver and a user.
pub fn validate_all_routed(ctx: &Context) -> Result<(), RouterError> {
    validate_nets(ctx, &collect_routable_nets(ctx))
}

/// Checks that the tree of each of `nets` with a driver and a user is bound to it, matches the
/// pips the context binds to the net, reaches every sink from the driver without cycles and
/// shares no wire or pip with another of `nets`. Collects every failure into one
/// [`RouterError::ValidationFailed`], with a few examples per category.
pub fn validate_nets(ctx: &Context, nets: &[NetId]) -> Result<(), RouterError> {
    let mut report = Report::default();
    let mut wire_claims: FxHashMap<WireId, Vec<NetId>> = FxHashMap::default();
    let mut pip_claims: FxHashMap<PipId, Vec<NetId>> = FxHashMap::default();
    for &net_idx in nets {
        let net = ctx.net(net_idx);
        if !net.is_alive() || net.num_users() == 0 {
            continue;
        }
        let Some(driver) = net.driver_cell_port() else {
            continue;
        };
        for (&wire, entry) in net.wires() {
            wire_claims.entry(wire).or_default().push(net_idx);
            if let Some(pip) = entry.pip {
                pip_claims.entry(pip).or_default().push(net_idx);
            }
            check_tree_wire(ctx, net_idx, wire, entry.pip, &mut report);
        }
        check_connections(ctx, &net, driver, &mut report);
    }
    check_bound_pips(ctx, nets, &mut report);

    let chipdb = ctx.chipdb();
    report_shared(
        ctx,
        Issue::WireConflict,
        &wire_claims,
        &mut report,
        |wire| format!("wire {} ({wire})", chipdb.wire_name(wire)),
    );
    report_shared(ctx, Issue::PipConflict, &pip_claims, &mut report, |pip| {
        format!("pip {pip}")
    });
    report.finish()
}

/// A category of failure, in the order the report lists them.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::IntoStaticStr)]
enum Issue {
    #[strum(serialize = "nets with unplaced driver cell")]
    UnplacedDriver,
    #[strum(serialize = "nets with unplaced user cell")]
    UnplacedUser,
    #[strum(serialize = "driver BEL pins with no wire")]
    MissingSourceWire,
    #[strum(serialize = "user BEL pins with no wire")]
    MissingSinkWire,
    #[strum(serialize = "nets whose source wire is not in the routing tree")]
    SourceNotInTree,
    #[strum(serialize = "sink wires missing from the routing tree")]
    SinkNotInTree,
    #[strum(serialize = "sinks not connected back to the source")]
    DisconnectedSink,
    #[strum(serialize = "wires claimed by more than one net")]
    WireConflict,
    #[strum(serialize = "pips claimed by more than one net")]
    PipConflict,
    #[strum(serialize = "wires listed in a net but not bound to it in the context")]
    WireBindingMismatch,
    #[strum(serialize = "pips listed in a net but not bound to it in the context")]
    PipBindingMismatch,
    #[strum(serialize = "pips the arch makes unavailable in the current placement")]
    UnavailablePip,
    #[strum(serialize = "wires a PCF prohibits")]
    ProhibitedWire,
    #[strum(serialize = "listed pips that drive another wire")]
    PipDrivesAnotherWire,
    #[strum(serialize = "pips bound to a net in the context but not listed in its tree")]
    UnlistedBoundPip,
    #[strum(serialize = "wires a net drives through two pips")]
    WireDrivenTwice,
}

#[derive(Default)]
struct Bucket {
    total: usize,
    examples: Vec<String>,
}

#[derive(Default)]
struct Report {
    buckets: BTreeMap<Issue, Bucket>,
}

impl Report {
    const MAX_EXAMPLES: usize = 10;

    fn add(&mut self, issue: Issue, example: impl FnOnce() -> String) {
        let bucket = self.buckets.entry(issue).or_default();
        bucket.total += 1;
        if bucket.examples.len() < Self::MAX_EXAMPLES {
            bucket.examples.push(example());
        }
    }

    fn finish(self) -> Result<(), RouterError> {
        if self.buckets.is_empty() {
            return Ok(());
        }
        let total: usize = self.buckets.values().map(|bucket| bucket.total).sum();
        let mut lines = vec![format!("Routing validation failed ({total} issues):")];
        for (issue, Bucket { total, examples }) in self.buckets {
            let label: &str = issue.into();
            let shown = if total > examples.len() {
                format!(", showing first {}", examples.len())
            } else {
                String::new()
            };
            lines.push(format!("  {label} ({total} total{shown})"));
            lines.extend(examples.iter().map(|example| format!("    - {example}")));
        }
        Err(RouterError::ValidationFailed(lines.join("\n") + "\n"))
    }
}

fn check_tree_wire(
    ctx: &Context,
    net: NetId,
    wire: WireId,
    pip: Option<PipId>,
    report: &mut Report,
) {
    let chipdb = ctx.chipdb();
    let net_name = ctx.net(net).name();
    let wire_name = chipdb.wire_name(wire);
    let mismatch = |binding: Option<(NetId, PlaceStrength)>| match binding {
        Some((owner, _)) if owner == net => None,
        Some((owner, _)) => Some(format!("bound to net '{}'", ctx.net(owner).name())),
        None => Some("unbound".to_owned()),
    };
    if ctx.is_wire_prohibited(wire) {
        report.add(Issue::ProhibitedWire, || {
            format!("net '{net_name}' binds prohibited wire {wire_name} ({wire})")
        });
    }
    if let Some(state) = mismatch(ctx.wire_binding(wire)) {
        report.add(Issue::WireBindingMismatch, || {
            format!("net '{net_name}' lists wire {wire_name} ({wire}) but wire is {state}")
        });
    }
    let Some(pip) = pip else {
        return;
    };
    let driven = chipdb.pip_dst_wire(pip);
    if driven != wire {
        report.add(Issue::PipDrivesAnotherWire, || {
            format!(
                "net '{net_name}' lists wire {wire_name} ({wire}) through pip {pip}, which drives wire {} ({driven})",
                chipdb.wire_name(driven)
            )
        });
    }
    if !ctx.check_pip_avail(pip) {
        report.add(Issue::UnavailablePip, || {
            format!("net '{net_name}' uses unavailable pip {pip}")
        });
    }
    if let Some(state) = mismatch(ctx.pip_binding(pip)) {
        report.add(Issue::PipBindingMismatch, || {
            format!("net '{net_name}' lists pip {pip} but pip is {state}")
        });
    }
}

fn check_connections(ctx: &Context, net: &Net<'_>, driver: CellPin, report: &mut Report) {
    let chipdb = ctx.chipdb();
    let net_name = net.name();
    let pin_of = |pin: CellPin| {
        let cell = ctx.cell(pin.cell).name();
        format!("cell '{cell}' pin '{}'", ctx.name_of(pin.port))
    };
    let pin_without_wire = |pin: CellPin| {
        let bel = placement_name(ctx, pin.cell);
        format!(
            "BEL '{bel}' has no wire for pin '{}'",
            ctx.name_of(pin.port)
        )
    };
    let source_wire = match ctx.cell_pin_wire(driver) {
        Ok(wire) => wire,
        Err(PinWireFault::Unplaced) => {
            return report.add(Issue::UnplacedDriver, || {
                format!("net '{net_name}': driver {} is not placed", pin_of(driver))
            });
        }
        Err(PinWireFault::NoWire) => {
            return report.add(Issue::MissingSourceWire, || {
                format!("net '{net_name}': driver {}", pin_without_wire(driver))
            });
        }
    };
    if !net.wires().contains_key(&source_wire) {
        report.add(Issue::SourceNotInTree, || {
            format!(
                "net '{net_name}': source wire {} ({source_wire}) not present in routing tree (tree has {} wires)",
                chipdb.wire_name(source_wire),
                net.wires().len()
            )
        });
    }
    for &user in net.users().iter().filter(|user| user.is_valid()) {
        let sink_wire = match ctx.cell_pin_wire(user) {
            Ok(wire) => wire,
            Err(PinWireFault::Unplaced) => {
                report.add(Issue::UnplacedUser, || {
                    format!("net '{net_name}': user {} is not placed", pin_of(user))
                });
                continue;
            }
            Err(PinWireFault::NoWire) => {
                report.add(Issue::MissingSinkWire, || {
                    format!("net '{net_name}': user {}", pin_without_wire(user))
                });
                continue;
            }
        };
        let sink = || {
            format!(
                "net '{net_name}': sink wire {} ({sink_wire}) for {}",
                chipdb.wire_name(sink_wire),
                pin_of(user)
            )
        };
        if !net.wires().contains_key(&sink_wire) {
            report.add(Issue::SinkNotInTree, || {
                format!("{} not in routing tree", sink())
            });
        } else if let Err(cause) = climb_to_source(chipdb, net, sink_wire, source_wire) {
            report.add(Issue::DisconnectedSink, || {
                format!("{} not connected to source ({cause})", sink())
            });
        }
    }
}

/// Follows parent pips from `sink_wire`. A constant net's chain may end at any tile's tied wire
/// with the driver's `const_value`, not only at `source_wire`.
fn climb_to_source(
    chipdb: &ChipDb,
    net: &Net<'_>,
    sink_wire: WireId,
    source_wire: WireId,
) -> Result<(), &'static str> {
    let const_value = chipdb.wire_info(source_wire).const_value;
    let mut seen: FxHashSet<WireId> = FxHashSet::default();
    let mut wire = sink_wire;
    while wire != source_wire {
        let entry = net.wires().get(&wire);
        if entry.is_some() && const_value != 0 && chipdb.wire_info(wire).const_value == const_value
        {
            break;
        }
        if !seen.insert(wire) {
            return Err("cycle detected in parent-pip chain");
        }
        let parent = entry.ok_or("parent chain left the routing tree")?.pip;
        let pip = parent.ok_or("reached a wire with no parent pip before hitting the source")?;
        wire = chipdb.pip_src_wire(pip);
    }
    Ok(())
}

fn check_bound_pips(ctx: &Context, nets: &[NetId], report: &mut Report) {
    let chipdb = ctx.chipdb();
    let checked: FxHashSet<NetId> = nets.iter().copied().collect();
    let mut drivers: FxHashMap<(NetId, WireId), Vec<PipId>> = FxHashMap::default();
    for (pip, net, _) in ctx.bound_pips() {
        if !checked.contains(&net) {
            continue;
        }
        let wire = chipdb.pip_dst_wire(pip);
        drivers.entry((net, wire)).or_default().push(pip);
        let listed = ctx.net(net).wires().get(&wire).and_then(|entry| entry.pip);
        if listed != Some(pip) {
            report.add(Issue::UnlistedBoundPip, || {
                format!(
                    "net '{}' binds pip {pip} into wire {} ({wire}), but its tree lists {listed:?} there",
                    ctx.net(net).name(),
                    chipdb.wire_name(wire)
                )
            });
        }
    }
    for ((net, wire), pips) in drivers.iter().filter(|(_, pips)| pips.len() > 1) {
        report.add(Issue::WireDrivenTwice, || {
            format!(
                "net '{}' binds {} pips that drive wire {} ({wire}): {pips:?}",
                ctx.net(*net).name(),
                pips.len(),
                chipdb.wire_name(*wire)
            )
        });
    }
}

fn report_shared<K: Copy>(
    ctx: &Context,
    issue: Issue,
    claims: &FxHashMap<K, Vec<NetId>>,
    report: &mut Report,
    describe: impl Fn(K) -> String,
) {
    const NAMED_OWNERS: usize = 3;
    for (&resource, owners) in claims.iter().filter(|(_, owners)| owners.len() > 1) {
        report.add(issue, || {
            let named: Vec<&str> = owners
                .iter()
                .take(NAMED_OWNERS)
                .map(|&net| ctx.net(net).name())
                .collect();
            let more = if owners.len() > NAMED_OWNERS {
                ", ..."
            } else {
                ""
            };
            format!(
                "{} claimed by {} nets: {}{more}",
                describe(resource),
                owners.len(),
                named.join(", ")
            )
        });
    }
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
