//! Clusters from the [`SiteLinks`] of the chipdb. A pin that no tile routing reaches, such as a
//! `CARRY4` S or CIN pin, holds its driver in the slot at the other end of its link. So does a pin
//! that would take the site input of another net of its cell, such as DI0 beside CYINIT.

use std::collections::{BTreeMap, VecDeque};

use rustc_hash::FxHashMap;

use super::helpers::{connect_port, disconnect_port, join_cluster, start_cluster, ClusterOffset};
use super::PackerError;
use crate::chipdb::Loc;
use crate::context::{BucketPin, Context, SiteLink, SiteLinks, LUT_CELL_TYPE};
use crate::netlist::{CellId, CellPin, PortType, Property};

const PASS_THROUGH_INIT: &str = "10";
const PASS_THROUGH_INPUT: &str = "A1";
/// The logical output of a LUT on either LUT BEL. The pair fixup moves it to O5 on an xN5LUT.
const PASS_THROUGH_OUTPUT: &str = "O6";

/// What packing over the links changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkedPacking {
    pub cloned_luts: usize,
    pub pass_through_luts: usize,
    pub clusters: usize,
}

/// Give every captive or crowded pin a driver of its own, then cluster the pins with their
/// drivers.
pub fn pack_linked_cells(
    ctx: &mut Context,
    links: &SiteLinks,
) -> Result<LinkedPacking, PackerError> {
    let mut packing = LinkedPacking::default();
    let held = hold_captive_drivers(ctx, links, &mut packing)?;
    packing.clusters = cluster_held_cells(ctx, &held)?;
    Ok(packing)
}

/// `user` sits `offset` from `driver`.
struct HeldDriver {
    user: CellId,
    driver: CellId,
    offset: Loc,
}

fn captive_pins(ctx: &Context, links: &SiteLinks) -> Vec<CellPin> {
    let mut pins_of: BTreeMap<_, Vec<_>> = BTreeMap::new();
    for kind in links.captive_pins() {
        pins_of.entry(kind.bucket).or_default().push(kind.pin);
    }
    let mut pins = Vec::new();
    for (cell, info) in ctx.design.iter_alive_cells() {
        let captive = pins_of.get(&ctx.resolve_bucket(info.cell_type));
        let connected = captive.into_iter().flatten();
        let connected = connected.filter(|&&pin| info.port_net(pin).is_some());
        pins.extend(connected.map(|&pin| CellPin::new(cell, pin)));
    }
    pins
}

/// The pins that have a link from a LUT and share their only site input with another net.
fn crowded_pins(ctx: &Context, links: &SiteLinks) -> Vec<CellPin> {
    let Some(inputs) = ctx.site_inputs() else {
        return Vec::new();
    };
    let cells = ctx.design.iter_alive_cells();
    let crowded = cells.flat_map(|(cell, info)| {
        let bels = ctx.bucket_bel_list(info.cell_type);
        let bel = bels.first();
        bel.map_or_default(|&bel| inputs.crowded_pins(ctx, cell, bel))
    });
    crowded
        .filter(|&pin| lut_link(ctx, links, BucketPin::of(ctx, pin)).is_some())
        .collect()
}

/// A driver serves one captive or crowded pin. Another pin on its net gets a copy of the driver,
/// and a pin whose driver has no link to it gets a pass-through LUT.
fn hold_captive_drivers(
    ctx: &mut Context,
    links: &SiteLinks,
    packing: &mut LinkedPacking,
) -> Result<Vec<HeldDriver>, PackerError> {
    let mut held: Vec<HeldDriver> = Vec::new();
    let mut user_of: FxHashMap<CellId, CellPin> = FxHashMap::default();
    let mut users = captive_pins(ctx, links);
    users.extend(crowded_pins(ctx, links));
    for user in users {
        let net = ctx.design.cell(user.cell).port_net(user.port);
        let Some(driver) = net.and_then(|net| ctx.design.net(net).driver()) else {
            continue;
        };
        let user_kind = BucketPin::of(ctx, user);
        let link = links.between(BucketPin::of(ctx, driver), user_kind).next();
        let link = link.copied();
        let taken_by = user_of.get(&driver.cell).copied();
        let (driver, link) = match (link, taken_by) {
            (Some(link), None) => (driver.cell, link),
            (Some(link), Some(_)) if is_lut(ctx, driver.cell) => {
                packing.cloned_luts += 1;
                (clone_driver(ctx, driver, user), link)
            }
            (Some(_), Some(other)) => {
                return Err(PackerError::Generic(format!(
                    "{} drives both {} and {}, but its dedicated wire reaches one pin. Give each \
                     pin a driver of its own",
                    pin_name(ctx, driver),
                    pin_name(ctx, other),
                    pin_name(ctx, user)
                )));
            }
            (None, _) => {
                let Some(link) = lut_link(ctx, links, user_kind) else {
                    continue;
                };
                packing.pass_through_luts += 1;
                (insert_pass_through(ctx, user, link), link)
            }
        };
        user_of.insert(driver, user);
        held.push(HeldDriver {
            user: user.cell,
            driver,
            offset: link.offset,
        });
    }
    Ok(held)
}

fn pin_name(ctx: &Context, pin: CellPin) -> String {
    let cell = ctx.name_of(ctx.design.cell(pin.cell).name);
    format!("{cell}.{}", ctx.name_of(pin.port))
}

fn is_lut(ctx: &Context, cell: CellId) -> bool {
    ctx.name_of(ctx.resolve_bucket(ctx.design.cell(cell).cell_type)) == LUT_CELL_TYPE
}

fn lut_link(ctx: &Context, links: &SiteLinks, user: BucketPin) -> Option<SiteLink> {
    let mut links = links.into_pin(user);
    let from_lut = links.find(|link| ctx.name_of(link.driver.bucket) == LUT_CELL_TYPE);
    from_lut.copied()
}

/// Move `user` from its net to a new net that `pin` of `cell` drives.
fn drive_from(ctx: &mut Context, cell: CellId, pin: CellPin, user: CellPin) {
    let net = ctx.design.add_net(ctx.design.cell(cell).name);
    ctx.design.cell_edit(cell).add_port(pin.port, PortType::Out);
    connect_port(ctx, cell, pin.port, net);
    disconnect_port(ctx, user.cell, user.port);
    connect_port(ctx, user.cell, user.port, net);
}

fn clone_driver(ctx: &mut Context, driver: CellPin, user: CellPin) -> CellId {
    let original = ctx.design.cell(driver.cell);
    let name = format!("{}$for${}", ctx.name_of(original.name), pin_name(ctx, user));
    let cell_type = original.cell_type;
    let params = original.params.clone();
    let mut inputs: Vec<_> = original
        .ports()
        .keys()
        .filter(|&&port| original.port_type(port) == Some(PortType::In))
        .map(|&port| (port, original.port_net(port)))
        .collect();
    inputs.sort_unstable_by_key(|&(name, _)| name);
    let clone = ctx.design.add_cell(ctx.id(&name), cell_type);
    for (key, value) in params {
        ctx.design.cell_edit(clone).set_param(key, value);
    }
    for (port, net) in inputs {
        ctx.design.cell_edit(clone).add_port(port, PortType::In);
        if let Some(net) = net {
            connect_port(ctx, clone, port, net);
        }
    }
    drive_from(ctx, clone, driver, user);
    clone
}

fn insert_pass_through(ctx: &mut Context, user: CellPin, link: SiteLink) -> CellId {
    let source = ctx.design.cell(user.cell).port_net(user.port);
    let source = source.expect("a held pin is connected");
    let name = ctx.id(&format!("$pass_through${}", pin_name(ctx, user)));
    let lut = ctx.design.add_cell(name, link.driver.bucket);
    let (init, input) = (ctx.id("INIT"), ctx.id(PASS_THROUGH_INPUT));
    ctx.design
        .cell_edit(lut)
        .set_param(init, Property::BitVector(PASS_THROUGH_INIT.to_owned()))
        .add_port(input, PortType::In);
    connect_port(ctx, lut, input, source);
    let output = ctx.id(PASS_THROUGH_OUTPUT);
    drive_from(ctx, lut, CellPin::new(lut, output), user);
    lut
}

/// Cluster the cells that `held` joins, directly or through others. The root is the member whose
/// type has the fewest BELs. Returns the number of clusters.
fn cluster_held_cells(ctx: &mut Context, held: &[HeldDriver]) -> Result<usize, PackerError> {
    let mut neighbours: BTreeMap<CellId, Vec<(CellId, Loc)>> = BTreeMap::new();
    for link in held {
        let Loc { x, y, z } = link.offset;
        let to_user = neighbours.entry(link.driver).or_default();
        to_user.push((link.user, link.offset));
        let to_driver = neighbours.entry(link.user).or_default();
        to_driver.push((link.driver, Loc::new(-x, -y, -z)));
    }
    let bels = |ctx: &Context, cell: CellId| {
        let bucket = ctx.resolve_bucket(ctx.design.cell(cell).cell_type);
        ctx.bucket_bel_list(bucket).len()
    };
    let mut roots: Vec<(usize, CellId)> = neighbours
        .keys()
        .map(|&cell| (bels(ctx, cell), cell))
        .collect();
    roots.sort_unstable();
    let mut clusters = 0;
    for (_, root) in roots {
        if ctx.design.cell(root).cluster.is_some() {
            continue;
        }
        cluster_from(ctx, root, &neighbours)?;
        clusters += 1;
    }
    Ok(clusters)
}

fn cluster_from(
    ctx: &mut Context,
    root: CellId,
    neighbours: &BTreeMap<CellId, Vec<(CellId, Loc)>>,
) -> Result<(), PackerError> {
    start_cluster(ctx, root, 0, false);
    let mut at: FxHashMap<CellId, Loc> = FxHashMap::from_iter([(root, Loc::new(0, 0, 0))]);
    let mut queue = VecDeque::from([root]);
    while let Some(cell) = queue.pop_front() {
        let from = at[&cell];
        for &(next, step) in &neighbours[&cell] {
            let to = Loc::new(from.x + step.x, from.y + step.y, from.z + step.z);
            if let Some(&known) = at.get(&next) {
                if known != to {
                    return Err(PackerError::Generic(format!(
                        "the dedicated wires of {} hold it at both {known} and {to} from {}. \
                         Give each pin a driver of its own",
                        ctx.name_of(ctx.design.cell(next).name),
                        ctx.name_of(ctx.design.cell(root).name)
                    )));
                }
                continue;
            }
            at.insert(next, to);
            let offset = ClusterOffset {
                x: to.x,
                y: to.y,
                z: to.z,
                abs_z: false,
            };
            join_cluster(ctx, root, next, offset);
            queue.push_back(next);
        }
    }
    Ok(())
}
