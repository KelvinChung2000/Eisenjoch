use crate::compile::{Checked, check};
use crate::fault::{Faults, Sources, settled, without_open};
use crate::prepare::prepared;
use crate::route_reader::{FoundStep, Position, exit_name, start_name, step_name};
use crate::route_writer::{End, Track, fewest_steps, through_step};
use crate::router::{Found, Gap, Router};
use crate::{DesignError, Device, Diagnostic, Fault};
use fasm::{
    Design, Hop, Item, Link, Net, NetStatement, NetStatementKind, Route, RouteStart, Step, WireName,
};
use std::iter;

/// What [`route`] fills.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteOptions {
    /// Patterns for the names of nets, where `*` stands for any text. The gaps of a net that
    /// matches none of them stay open. An empty list is for every net.
    pub nets: Vec<String>,
}

impl RouteOptions {
    fn has(&self, net: &str) -> bool {
        self.nets.is_empty() || self.nets.iter().any(|pattern| matches(pattern, net))
    }
}

/// Whether `pattern` stands for `name`. Its `*` is any text.
fn matches(pattern: &str, name: &str) -> bool {
    let Some((first, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let Some(name) = name.strip_prefix(first) else {
        return false;
    };
    let ends = name.char_indices().map(|(index, _)| index);
    ends.chain([name.len()])
        .any(|end| matches(rest, &name[end..]))
}

/// `design` with a path in the place of each gap. Each path has the fewest PIPs that are free, in
/// the order of the nets. No net moves to make room. The rest of the design stays as it is.
///
/// Fails with each gap that has no path, and with the faults that
/// [`compile`](crate::compile) finds.
pub fn route(
    design: &Design,
    device: &Device,
    options: &RouteOptions,
) -> Result<Design, DesignError> {
    check_patterns(design, options)?;
    let open = prepared(design, device)?;
    let checked = check_but_gaps(&open, device)?;
    let is_chosen = |net: &Net| options.has(&net.name) && net.statements.iter().any(is_open);
    if !nets(&open).any(is_chosen) {
        return Ok(design.clone());
    }
    let sources = Sources::of(&open);
    let gaps = nets(&open).enumerate().flat_map(|(index, net)| {
        let open = net.statements.iter().filter(|statement| is_open(statement));
        open.filter_map(route_of).map(move |route| (index, route))
    });
    let mut filler = Filler {
        device,
        router: Router::new(checked, gaps, sources, device),
        faults: Faults::new(sources),
    };
    let mut place = 0..;
    let items = iter::zip(&design.items, &open.items).map(|(item, open)| {
        let Item::Net(net) = open else {
            return item.clone();
        };
        let place = place.next().expect("the numbers have no end");
        match is_chosen(net) {
            true => Item::Net(filler.net(net, place)),
            false => item.clone(),
        }
    });
    let result = Design {
        items: items.collect(),
        ..design.clone()
    };
    settled(filler.faults.found)?;
    check_but_gaps(&*prepared(&result, device)?, device)?;
    Ok(result)
}

/// Checks everything but the gaps.
fn check_but_gaps<'a>(design: &'a Design, device: &'a Device) -> Result<Checked<'a>, DesignError> {
    check(design, device, design.version(), drop).map_err(without_open)
}

fn route_of(statement: &NetStatement) -> Option<&Route> {
    match &statement.kind {
        Some(NetStatementKind::Route(route)) => Some(route),
        _ => None,
    }
}

/// Whether `statement` is a path with a gap.
fn is_open(statement: &NetStatement) -> bool {
    route_of(statement).is_some_and(|route| route.hops.iter().any(|hop| hop.link == Link::Gap))
}

fn check_patterns(design: &Design, options: &RouteOptions) -> Result<(), DesignError> {
    let is_unknown = |pattern: &&String| !nets(design).any(|net| matches(pattern, &net.name));
    let unknown = options.nets.iter().filter(is_unknown);
    settled(
        unknown
            .map(|pattern| Diagnostic {
                fault: Fault::UnknownNet(pattern.clone()),
                location: None,
            })
            .collect(),
    )
}

fn nets(design: &Design) -> impl Iterator<Item = &Net> {
    design.items.iter().filter_map(|item| match item {
        Item::Net(net) => Some(net),
        _ => None,
    })
}

struct Filler<'a> {
    device: &'a Device,
    router: Router<'a>,
    faults: Faults<'a>,
}

/// The PIPs of a gap in the text of a route.
struct Text {
    /// The wire where the route leaves the rest of its net, if that is not where it starts.
    start: Option<WireName>,
    /// The steps before the one that ends the gap. No wire has its tile in its `step`.
    steps: Vec<NewStep>,
}

/// A step of a new route. `tile` is the one of a wire, also if `step` has none.
struct NewStep {
    link: Link,
    step: Step,
    tile: Option<String>,
}

impl Filler<'_> {
    /// `net`, which is at `place` among the nets, with its gaps filled.
    fn net(&mut self, net: &Net, place: usize) -> Net {
        let mut net = net.clone();
        for index in 0..net.statements.len() {
            if is_open(&net.statements[index]) {
                let route = self.route(&net, place, index);
                net.statements[index].kind = Some(NetStatementKind::Route(route));
            }
        }
        net
    }

    /// Fills each gap of the route at `index` in `net`. A fault leaves the others to fill.
    fn route(&mut self, net: &Net, place: usize, index: usize) -> Route {
        let statement = &net.statements[index];
        let route = route_of(statement).expect("the statement is a path");
        let (first, ends) = self.router.way_points(route);
        let mut position = first;
        let mut start = route.start.clone();
        let mut tile = route.start.tile();
        let mut from = start_name(&start);
        let mut steps = Vec::with_capacity(route.hops.len());
        for (hop, (Hop { link, step }, sink)) in iter::zip(&route.hops, ends).enumerate() {
            if let Step::Wire {
                tile: Some(named), ..
            } = step
            {
                tile = Some(named);
            }
            let to = step_name(step, tile);
            let mut link = *link;
            if link == Link::Gap {
                let may_leave = hop == 0 && names_start(net, index);
                let gap = Gap {
                    net: place,
                    start: position,
                    sink,
                };
                match self.router.fill(gap) {
                    Ok(found) => {
                        let text = self.text(gap, found, may_leave);
                        start = text.start.map_or(start, RouteStart::Wire);
                        steps.extend(text.steps);
                        link = Link::Path;
                    }
                    Err(obstacle) => {
                        let obstacle = *obstacle;
                        let fault = Fault::NoPath { from, to, obstacle };
                        self.faults.report(fault, statement.span.as_ref());
                    }
                }
            }
            steps.push(NewStep {
                link,
                step: step.clone(),
                tile: tile.map(str::to_owned),
            });
            from = exit_name(step, tile);
            position = Position::Wire(sink.exit(self.device));
        }
        let hops = written_hops(&start, steps);
        Route { start, hops }
    }

    /// Writes the path that `found` has for `gap`. With `may_leave` it can start where it leaves
    /// the rest of its net.
    fn text(&self, gap: Gap, Found { known, new }: Found, may_leave: bool) -> Text {
        let device = self.device;
        let is_wire = matches!(gap.sink, FoundStep::Wire(_));
        let leaves = may_leave && !known.is_empty() && !(new.is_empty() && is_wire);
        let pips = if leaves { new } else { [known, new].concat() };
        let first = pips.first().map(|&pip| device.endpoints(pip).0);
        let entry = gap.sink.entry(device);
        let is_constant = matches!(gap.start, Position::Constant(_));
        let leaves_at = leaves.then(|| first.unwrap_or(entry));
        let track = Track {
            start: leaves_at.map_or(gap.start, Position::Wire),
            tie_off: first.filter(|_| is_constant && !leaves),
            pips,
            end: match is_wire {
                true => End::Wire(entry),
                false => End::Pin(entry),
            },
        };
        let mut steps = fewest_steps(device, &track);
        steps.pop();
        let steps = steps.into_iter().map(|found| {
            let (step, tile) = match found {
                FoundStep::Through(pip) => (through_step(device, pip), None),
                found => {
                    let WireName { tile, wire } = device.wire_name(found.entry(device));
                    (Step::Wire { tile: None, wire }, Some(tile))
                }
            };
            NewStep {
                link: Link::Path,
                step,
                tile,
            }
        });
        Text {
            start: leaves_at.map(|wire| device.wire_name(wire)),
            steps: steps.collect(),
        }
    }
}

/// Whether another statement of `net` names what the route at `index` starts at, so that this
/// route can start elsewhere.
fn names_start(net: &Net, index: usize) -> bool {
    let start = &route_of(&net.statements[index])
        .expect("the statement is a path")
        .start;
    if let RouteStart::Constant(constant) = start
        && net.constant == Some(*constant)
    {
        return true;
    }
    let others = (net.statements.iter().enumerate()).filter(|(other, _)| *other != index);
    { others }.any(|(_, other)| match &other.kind {
        Some(NetStatementKind::Outpin(pin)) => {
            matches!(start, RouteStart::Pin(name) if name == pin)
        }
        Some(NetStatementKind::Route(route)) => route.start == *start || has_step(route, start),
        _ => false,
    })
}

fn has_step(route: &Route, start: &RouteStart) -> bool {
    let mut current = route.start.tile();
    route.hops.iter().any(|hop| match (&hop.step, start) {
        (Step::Wire { tile, wire }, start) => {
            current = tile.as_deref().or(current);
            matches!(start, RouteStart::Wire(name)
                if name.wire == *wire && Some(name.tile.as_str()) == current)
        }
        (Step::Pin(pin), RouteStart::Pin(name)) => pin == name,
        _ => false,
    })
}

/// The hops of a route from `start`. A wire has its tile if its `step` has it, or if it is not
/// the one of the last wire before it.
fn written_hops(start: &RouteStart, mut steps: Vec<NewStep>) -> Vec<Hop> {
    let mut last = start.tile();
    for new in &mut steps {
        if let Step::Wire { tile, .. } = &mut new.step {
            if new.tile.as_deref() != last {
                tile.clone_from(&new.tile);
            }
            last = new.tile.as_deref();
        }
    }
    let hops = steps
        .into_iter()
        .map(|NewStep { link, step, .. }| Hop { link, step });
    hops.collect()
}
