//! Clusters from the dedicated connections of the chip database. Cells on both ends of such a
//! connection move as one, at the distances that most places of the device have.

use std::cmp::Reverse;
use std::collections::VecDeque;
use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use super::connections::{Connections, DedicatedPin};
use super::helpers::{join_cluster, leave_cluster, start_cluster, ClusterOffset};
use super::passes::CellTypePort;
use super::{ClusterFault, PackerError};
use crate::chipdb::BelId;
use crate::common::{IdString, PlaceStrength};
use crate::context::{BelPin, Context};
use crate::netlist::{CellId, CellPin, PortType};

/// A net from an output to an input that nothing else on the device can drive.
struct Link {
    driver: CellPin,
    user: CellPin,
    pin: Arc<DedicatedPin>,
}

/// A link of a [`Component`], between the places of its cells in the component.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Join {
    driver: usize,
    output: IdString,
    user: usize,
    input: IdString,
}

/// Cells that links hold together, in the order in which the links lead to them.
struct Component {
    cells: Vec<CellId>,
    shape: Shape,
    pins: Vec<Arc<DedicatedPin>>,
}

/// Components of one shape fit the same places.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Shape {
    types: Vec<IdString>,
    joins: Vec<Join>,
}

/// The distances of the cells from the first one, and a BEL of each kind for the first one.
struct Geometry {
    offsets: Vec<ClusterOffset>,
    starts: Vec<BelId>,
}

/// Make a cluster of all cells that dedicated connections join, and add the cells that can
/// reach a cluster or each other inside a tile. The validity check of the device must be set.
pub(super) fn cluster_by_connections(ctx: &mut Context) -> Result<(), PackerError> {
    let mut connections = Connections::default();
    let links = dedicated_links(ctx, &mut connections)?;
    check_dedicated_outputs(ctx, &mut connections, &links)?;
    let mut geometries: FxHashMap<Shape, Arc<Geometry>> = FxHashMap::default();
    let mut starts: FxHashMap<CellId, Arc<Geometry>> = FxHashMap::default();
    for component in components(ctx, &links) {
        let geometry = if let Some(geometry) = geometries.get(&component.shape) {
            Arc::clone(geometry)
        } else {
            let geometry = component.geometry(ctx);
            let geometry = geometry.ok_or_else(|| component.fault(ctx, ClusterFault::NoPlace));
            let geometry = Arc::new(geometry?);
            geometries.insert(component.shape.clone(), Arc::clone(&geometry));
            geometry
        };
        let root = component.cells[0];
        let place = geometry.offsets[0];
        start_cluster(ctx, root, place.z, place.abs_z);
        for (&cell, &offset) in component.cells.iter().zip(&geometry.offsets).skip(1) {
            join_cluster(ctx, root, cell, offset);
        }
        if !fits(ctx, root, &geometry.starts) {
            return Err(component.refusal(ctx));
        }
        starts.insert(root, geometry);
    }
    let clusters = starts.len();
    let joined: usize = [Side::InFront, Side::Behind]
        .into_iter()
        .map(|side| join_neighbours(ctx, &mut connections, &starts, side))
        .sum();
    log::debug!("Made {clusters} clusters from dedicated connections and joined {joined} cells");
    Ok(())
}

fn type_port(ctx: &Context, pin: CellPin) -> CellTypePort {
    CellTypePort::new(ctx.design.cell(pin.cell).cell_type, pin.port)
}

fn dedicated_links(ctx: &Context, connections: &mut Connections) -> Result<Vec<Link>, PackerError> {
    let mut links = Vec::new();
    for (cell, info) in ctx.design.iter_alive_cells() {
        let mut inputs: Vec<_> = info
            .ports()
            .iter()
            .filter(|(_, port)| port.port_type() != PortType::Out)
            .filter_map(|(&port, data)| Some((port, data.net()?)))
            .filter(|&(port, net)| ctx.design.net(net).driver() != Some(CellPin::new(cell, port)))
            .collect();
        inputs.sort_unstable_by_key(|(port, _)| port.index());
        for (port, net) in inputs {
            let user = CellPin::new(cell, port);
            let Some(pin) = connections.dedicated(ctx, type_port(ctx, user)) else {
                continue;
            };
            let driver = ctx.design.net(net).driver();
            let fitting = driver.filter(|&driver| pin.has_driver(ctx, type_port(ctx, driver)));
            let Some(driver) = fitting else {
                if pin.is_routed_elsewhere {
                    continue;
                }
                return Err(PackerError::DedicatedPin {
                    cell: ctx.cell(cell).name().to_owned(),
                    port: ctx.name_of(port).to_owned(),
                    driver: driver.map_or_else(
                        || "nothing".to_owned(),
                        |driver| {
                            let cell = ctx.cell(driver.cell);
                            let port = ctx.name_of(driver.port);
                            format!("{}.{port} of cell {}", cell.cell_type(), cell.name())
                        },
                    ),
                    sources: pin.driver_names(ctx).join(", "),
                });
            };
            let cluster = ctx.design.cell(cell).cluster;
            if cluster.is_none() || cluster != ctx.design.cell(driver.cell).cluster {
                links.push(Link { driver, user, pin });
            }
        }
    }
    Ok(links)
}

/// Fails if an output of a logic cell drives a pin that its wires do not lead to.
fn check_dedicated_outputs(
    ctx: &Context,
    connections: &mut Connections,
    links: &[Link],
) -> Result<(), PackerError> {
    let linked: FxHashSet<CellPin> = links.iter().map(|link| link.user).collect();
    let cells = ctx.design.iter_alive_cells();
    for (cell, info) in cells.filter(|(_, info)| ctx.logic_cell(info.cell_type).is_some()) {
        for (&port, data) in info.ports() {
            let output = CellPin::new(cell, port);
            let Some(net) = data
                .net()
                .filter(|&net| ctx.net(net).driver() == Some(output))
            else {
                continue;
            };
            let stray = ctx
                .net(net)
                .connected_users()
                .find(|user| !linked.contains(user));
            let Some(stray) = stray else {
                continue;
            };
            if !connections.reaches_routing(ctx, type_port(ctx, output)) {
                return Err(PackerError::DedicatedOutput {
                    cell: ctx.cell(cell).name().to_owned(),
                    port: ctx.name_of(port).to_owned(),
                    user: ctx.pin_name(stray),
                });
            }
        }
    }
    Ok(())
}

/// The cells of `links` as connected components. Each starts at a cell of the type with the
/// fewest BELs that no other cell of its type drives.
fn components(ctx: &Context, links: &[Link]) -> Vec<Component> {
    let mut links_of: FxHashMap<CellId, Vec<usize>> = FxHashMap::default();
    for (index, link) in links.iter().enumerate() {
        for cell in [link.driver.cell, link.user.cell] {
            links_of.entry(cell).or_default().push(index);
        }
    }
    let cell_type = |cell: CellId| ctx.design.cell(cell).cell_type;
    let mut follows_own_type: FxHashSet<CellId> = FxHashSet::default();
    for link in links {
        if cell_type(link.driver.cell) == cell_type(link.user.cell) {
            follows_own_type.insert(link.user.cell);
        }
    }
    let mut roots: Vec<_> = links_of.keys().copied().collect();
    roots.sort_unstable_by_key(|&cell| {
        let bels = ctx.bels_valid_for_cell_type(cell_type(cell)).len();
        (bels, follows_own_type.contains(&cell), cell)
    });
    let mut placed: FxHashSet<CellId> = FxHashSet::default();
    let mut components = Vec::new();
    for root in roots {
        if placed.insert(root) {
            components.push(component(ctx, root, links, &links_of, &mut placed));
        }
    }
    components
}

fn component(
    ctx: &Context,
    root: CellId,
    links: &[Link],
    links_of: &FxHashMap<CellId, Vec<usize>>,
    placed: &mut FxHashSet<CellId>,
) -> Component {
    let mut places: FxHashMap<CellId, _> = FxHashMap::from_iter([(root, 0)]);
    let mut cells = vec![root];
    let mut waiting = VecDeque::from([root]);
    let mut done: FxHashSet<usize> = FxHashSet::default();
    let mut joins = Vec::new();
    let mut pins = Vec::new();
    while let Some(cell) = waiting.pop_front() {
        for &index in &links_of[&cell] {
            if !done.insert(index) {
                continue;
            }
            let link = &links[index];
            let [driver, user] = [link.driver.cell, link.user.cell].map(|cell| {
                *places.entry(cell).or_insert_with(|| {
                    placed.insert(cell);
                    cells.push(cell);
                    waiting.push_back(cell);
                    cells.len() - 1
                })
            });
            joins.push(Join {
                driver,
                output: link.driver.port,
                user,
                input: link.user.port,
            });
            pins.push(Arc::clone(&link.pin));
        }
    }
    let types = cells.iter().map(|&cell| ctx.design.cell(cell).cell_type);
    let types = types.collect();
    Component {
        cells,
        shape: Shape { types, joins },
        pins,
    }
}

impl Component {
    /// The BELs of all cells with the first one on `start`, or `None` where a link has no wire.
    fn bels(&self, ctx: &Context, start: BelId) -> Option<Vec<BelId>> {
        let mut bels: Vec<Option<BelId>> = vec![None; self.cells.len()];
        bels[0] = Some(start);
        for (join, pin) in self.shape.joins.iter().zip(&self.pins) {
            let output = |bel| BelPin::new(bel, join.output);
            match (bels[join.driver], bels[join.user]) {
                (Some(driver), Some(user)) => {
                    if !pin.connects(user, output(driver)) {
                        return None;
                    }
                }
                (Some(driver), None) => bels[join.user] = Some(pin.user(output(driver))?),
                (None, Some(user)) => {
                    let driver = CellTypePort::new(self.shape.types[join.driver], join.output);
                    bels[join.driver] = Some(pin.driver(ctx, user, driver)?);
                }
                (None, None) => unreachable!("a join leads to a cell that has a place"),
            }
        }
        bels.into_iter().collect()
    }

    /// The joins from the first cell to a cell of its type.
    fn chain_joins(&self) -> impl Iterator<Item = (&Join, &Arc<DedicatedPin>)> {
        let types = &self.shape.types;
        let joins = self.shape.joins.iter().zip(&self.pins);
        joins.filter(|(join, _)| join.driver == 0 && types[join.user] == types[0])
    }

    fn is_logic_chain(&self, ctx: &Context) -> bool {
        self.chain_joins().next().is_some() && ctx.logic_cell(self.shape.types[0]).is_some()
    }

    /// Whether no BEL of its tile leads to `start` by the wires of the chain. A chain of logic
    /// cells starts there, so it leaves the first slots of no tile to other logic.
    fn is_first_slot(&self, ctx: &Context, start: BelId) -> bool {
        self.chain_joins().all(|(join, pin)| {
            let output = CellTypePort::new(self.shape.types[0], join.output);
            pin.driver(ctx, start, output)
                .is_none_or(|driver| driver.tile() != start.tile())
        })
    }

    /// The offsets that most BELs of the first cell have. Rows without the BEL type, such as
    /// those of a clock spine, make the steps of a long chain differ from place to place.
    fn geometry(&self, ctx: &Context) -> Option<Geometry> {
        let chipdb = ctx.chipdb();
        let is_logic = self.is_logic_chain(ctx);
        let mut found: FxHashMap<Vec<[i32; 3]>, (usize, Vec<BelId>)> = FxHashMap::default();
        for &start in ctx.bels_valid_for_cell_type(self.shape.types[0]).iter() {
            if is_logic && !self.is_first_slot(ctx, start) {
                continue;
            }
            let Some(bels) = self.bels(ctx, start) else {
                continue;
            };
            let root = chipdb.bel_loc(start);
            let slot = if is_logic { 0 } else { root.z };
            let offsets = bels.iter().map(|&bel| {
                let loc = chipdb.bel_loc(bel);
                [loc.x - root.x, loc.y - root.y, loc.z - slot]
            });
            let (count, starts) = found.entry(offsets.collect()).or_default();
            *count += 1;
            let kind = |bel: BelId| (chipdb.tile_type_index(bel.tile()), bel.index());
            if starts.iter().all(|&other| kind(other) != kind(start)) {
                starts.push(start);
            }
        }
        let most = found
            .into_iter()
            .max_by_key(|(offsets, (count, _))| (*count, Reverse(offsets.clone())));
        let (offsets, (_, starts)) = most?;
        let offsets = offsets.into_iter().map(|[x, y, z]| ClusterOffset {
            x,
            y,
            z,
            abs_z: is_logic,
        });
        Some(Geometry {
            offsets: offsets.collect(),
            starts,
        })
    }

    fn refusal(&self, ctx: &Context) -> PackerError {
        let placed = self.cells.iter().find_map(|&cell| {
            let bel = ctx.design.cell(cell).bel?;
            Some(ClusterFault::Placed {
                cell: ctx.cell(cell).name().to_owned(),
                bel: ctx.bel_location(bel).to_string(),
            })
        });
        self.fault(ctx, placed.unwrap_or(ClusterFault::Refused))
    }

    fn fault(&self, ctx: &Context, fault: ClusterFault) -> PackerError {
        PackerError::Cluster {
            cell: ctx.cell(self.cells[0]).name().to_owned(),
            cells: self.cells.len(),
            fault,
        }
    }
}

/// Whether the cluster of `root` is legal on an empty device with `root` on one of `starts`.
fn fits(ctx: &mut Context, root: CellId, starts: &[BelId]) -> bool {
    starts.iter().any(|&start| {
        let is_bound = ctx.try_bind_bel(root, start, PlaceStrength::Weak).is_ok();
        if is_bound {
            ctx.try_unbind_cell(root)
                .expect("the cluster that was bound leaves its BELs");
        }
        is_bound
    })
}

/// Where a cell stands on the net that it shares with a cell without a cluster.
#[derive(Clone, Copy)]
enum Side {
    /// It drives an input of the cell.
    InFront,
    /// It is the only user of an output of the cell.
    Behind,
}

/// A cell that a wire inside a tile connects to another cell, with the step in z from it.
#[derive(Clone, Copy)]
struct Neighbour {
    cell: CellId,
    step: i32,
}

/// Put each cell without a cluster beside a [`neighbours`] cell on `side`, where the tile stays
/// legal. Returns the number of cells.
fn join_neighbours(
    ctx: &mut Context,
    connections: &mut Connections,
    geometries: &FxHashMap<CellId, Arc<Geometry>>,
    side: Side,
) -> usize {
    let cells: Vec<CellId> = ctx
        .design
        .iter_alive_cells()
        .map(|(cell, _)| cell)
        .collect();
    let mut joined = 0;
    let mut single: FxHashMap<IdString, Vec<BelId>> = FxHashMap::default();
    for cell in cells {
        if ctx.design.cell(cell).cluster.is_some() {
            continue;
        }
        for neighbour in neighbours(ctx, connections, cell, side) {
            let root = ctx.design.cell(neighbour.cell).cluster;
            let root = root.unwrap_or(neighbour.cell);
            let starts = match geometries.get(&root) {
                Some(geometry) => &geometry.starts,
                None => single
                    .entry(ctx.design.cell(root).cell_type)
                    .or_insert_with_key(|&cell_type| one_of_each_kind(ctx, cell_type)),
            };
            if joins(ctx, neighbour, cell, starts) {
                joined += 1;
                break;
            }
        }
    }
    joined
}

/// The cells on `side` of `cell` that wires inside a tile connect to it.
fn neighbours(
    ctx: &Context,
    connections: &mut Connections,
    cell: CellId,
    side: Side,
) -> Vec<Neighbour> {
    let mut ports: Vec<_> = ctx.design.cell(cell).ports().keys().copied().collect();
    ports.sort_unstable_by_key(|port| port.index());
    let mut found = Vec::new();
    for port in ports {
        let pin = CellPin::new(cell, port);
        let Some(net) = ctx.design.cell(cell).port_net(port) else {
            continue;
        };
        let Some(driver) = ctx.design.net(net).driver() else {
            continue;
        };
        let user = match side {
            Side::InFront => Some(pin),
            Side::Behind if driver.cell != cell => None,
            Side::Behind => {
                let mut users = ctx.net(net).connected_users();
                users.next().filter(|_| users.next().is_none())
            }
        };
        let Some(user) = user.filter(|user| user.cell != driver.cell) else {
            continue;
        };
        let steps = connections.local_steps(ctx, type_port(ctx, user), type_port(ctx, driver));
        found.extend(steps.into_iter().map(|step| match side {
            Side::InFront => Neighbour {
                cell: driver.cell,
                step,
            },
            Side::Behind => Neighbour {
                cell: user.cell,
                step: -step,
            },
        }));
    }
    found
}

/// Add `cell` to the cluster of `neighbour` if the cluster stays legal.
fn joins(ctx: &mut Context, neighbour: Neighbour, cell: CellId, starts: &[BelId]) -> bool {
    let cluster = ctx.design.cell(neighbour.cell).cluster;
    let root = cluster.unwrap_or(neighbour.cell);
    if cluster.is_none() {
        start_cluster(ctx, neighbour.cell, 0, false);
    }
    let place = ctx.cluster_offset(neighbour.cell);
    let offset = ClusterOffset {
        x: place.x,
        y: place.y,
        z: place.z + neighbour.step,
        abs_z: false,
    };
    join_cluster(ctx, root, cell, offset);
    let fits = fits(ctx, root, starts);
    if !fits {
        leave_cluster(ctx, cell);
        if cluster.is_none() {
            leave_cluster(ctx, neighbour.cell);
        }
    }
    fits
}

fn one_of_each_kind(ctx: &Context, cell_type: IdString) -> Vec<BelId> {
    let mut seen: FxHashSet<(i32, i32)> = FxHashSet::default();
    let bels = ctx.bels_valid_for_cell_type(cell_type);
    let kind = |bel: BelId| (ctx.chipdb().tile_type_index(bel.tile()), bel.index());
    bels.iter()
        .copied()
        .filter(|&bel| seen.insert(kind(bel)))
        .collect()
}
