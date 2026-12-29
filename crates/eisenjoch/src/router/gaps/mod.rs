//! Paths for the open parts of a design whose other paths are written.
//!
//! [`route_gaps`] negotiates over nodes and configuration bits as PathFinder does, and then
//! shortens one path at a time until no gap can get a shorter one while the others stay.

mod both_ends;
mod configuration;
mod ledger;
mod search;

use std::collections::BTreeSet;

pub use configuration::{ConfigBit, ConfigurationError, DesignBits, PipConfiguration};

use super::negotiation::NegotiationCfg;
use crate::chipdb::{PipId, WireId};
use crate::context::Context;
use crate::netlist::NetId;
use ledger::Demands;
use search::{Fixed, Path, Space, Unfound};

/// The paths that one search tries before it gives up on paths that need both values of a bit.
pub const MAX_PATHS: usize = 100;

/// The negotiation passes before a group of gaps in conflict loses its last gap.
const MAX_PASSES: usize = 30;

/// An open part of `net`. Its path leaves from any of `starts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gap {
    pub net: NetId,
    pub starts: GapStarts,
    pub end: WireId,
}

/// The wires that a gap can leave from. There is at least one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GapStarts {
    first: WireId,
    rest: Vec<WireId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a gap has no start wire. Give each gap at least one wire of its net.")]
pub struct NoStart;

impl GapStarts {
    pub fn iter(&self) -> impl Iterator<Item = WireId> + '_ {
        std::iter::once(self.first).chain(self.rest.iter().copied())
    }
}

impl From<WireId> for GapStarts {
    fn from(first: WireId) -> Self {
        let rest = Vec::new();
        Self { first, rest }
    }
}

impl TryFrom<Vec<WireId>> for GapStarts {
    type Error = NoStart;

    fn try_from(mut wires: Vec<WireId>) -> Result<Self, NoStart> {
        let first = wires.pop().ok_or(NoStart)?;
        Ok(Self { first, rest: wires })
    }
}

/// Something in the design that a gap cannot change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Obstacle {
    /// `net` holds the node, or a gap of `net` ends or starts there. A gap also meets its own
    /// net, where another pip drives the node or where its path would close a loop.
    #[error("wire {wire} belongs to net {}", net.raw())]
    Node { wire: WireId, net: NetId },
    /// The context does not make the pip available.
    #[error("pip {0} is not available")]
    Pip(PipId),
    /// The design sets the bit to another value than the path needs.
    #[error("bit {} of tile {} is set to the other value", .0.number, .0.tile)]
    Bit(ConfigBit),
}

/// What two gaps cannot share.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Contested {
    #[error("wire {0}")]
    Node(WireId),
    #[error("both values of bit {} of tile {}", .0.number, .0.tile)]
    Bit(ConfigBit),
}

/// Why a gap has no path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GapFailure {
    #[error("no path of the device leads from a start of the gap to its end. Choose another end.")]
    NoPath,
    /// `by` is the first obstacle on the shortest path of the empty device.
    #[error("no free path fills the gap. The shortest path of the device stops because {by}. Make room, or write the path.")]
    Blocked { by: Obstacle },
    /// Negotiation left `at` to the gap with index `gap`.
    #[error("the gap and gap {gap} of net {} need {at}. Make room for one of them, or write its path.", net.raw())]
    Outbid {
        gap: usize,
        net: NetId,
        at: Contested,
    },
    /// The search stopped after [`MAX_PATHS`] paths. `bit` is a bit of one of them.
    #[error("each of the {MAX_PATHS} shortest paths needs both values of a bit, such as bit {} of tile {}. Write the path.", bit.number, bit.tile)]
    SelfConflict { bit: ConfigBit },
}

/// A path for each gap, in the order of `gaps`: its pips from a start to the end, with those
/// that the net already uses. Binds nothing, and keeps what is bound in `ctx`.
///
/// No gap could have a path with fewer new pips while the other paths stay. The one exception is
/// a gap whose [`MAX_PATHS`] shortest paths need both values of a bit, which is logged.
pub fn route_gaps(
    ctx: &Context,
    gaps: &[Gap],
    configuration: &PipConfiguration<'_>,
) -> Vec<Result<Vec<PipId>, GapFailure>> {
    let mut router = GapRouter {
        fixed: Fixed::new(ctx, gaps, configuration),
        cfg: NegotiationCfg::default(),
        demands: Demands::default(),
        paths: Vec::with_capacity(gaps.len()),
    };
    router.route_each();
    router.negotiate();
    router.shorten();
    let paths = router.paths.into_iter();
    paths.map(|path| path.map(|path| path.pips)).collect()
}

/// Whether a gap can have a path with fewer new pips.
enum Shorter {
    Path(Path),
    /// `always` holds until the net of the gap changes, whatever the other nets do.
    No {
        always: bool,
    },
}

struct GapRouter<'a> {
    fixed: Fixed<'a>,
    cfg: NegotiationCfg,
    demands: Demands,
    paths: Vec<Result<Path, GapFailure>>,
}

impl GapRouter<'_> {
    fn route_each(&mut self) {
        for gap in 0..self.fixed.tasks.len() {
            let space = self.negotiable(self.cfg.initial_present_cost);
            let path = match self.fixed.find(gap, space, &self.demands) {
                Ok(path) => {
                    self.demands.add(gap, &path);
                    Ok(path)
                }
                Err(Unfound::NoPath) => Err(self.fixed.failure(gap)),
                Err(Unfound::GaveUp { bit }) => Err(GapFailure::SelfConflict { bit }),
            };
            self.paths.push(path);
        }
    }

    fn negotiate(&mut self) {
        let mut present_cost = self.cfg.initial_present_cost;
        let mut pass = 0;
        loop {
            let contested: Vec<usize> = (0..self.paths.len())
                .filter(|&gap| self.first_rival(gap).is_some())
                .collect();
            if contested.is_empty() {
                return;
            }
            if pass == MAX_PASSES {
                self.give_up_last_of_each_group(&contested);
                present_cost = self.cfg.initial_present_cost;
                pass = 0;
                continue;
            }
            pass += 1;
            present_cost *= self.cfg.present_cost_growth;
            self.demands.update_history(self.cfg.history_decay);
            for gap in contested {
                if self.first_rival(gap).is_none() {
                    continue;
                }
                let space = self.negotiable(present_cost);
                if let Ok(path) = self.fixed.find(gap, space, &self.demands) {
                    self.replace(gap, Ok(path));
                }
            }
        }
    }

    fn give_up_last_of_each_group(&mut self, contested: &[usize]) {
        let mut grouped = BTreeSet::new();
        let mut outbid = Vec::new();
        for &gap in contested {
            if !grouped.insert(gap) {
                continue;
            }
            let mut last = gap;
            let mut waiting = vec![gap];
            while let Some(gap) = waiting.pop() {
                last = last.max(gap);
                let rivals = self.rivals(gap).map(|(rival, _)| rival);
                waiting.extend(rivals.filter(|&rival| grouped.insert(rival)));
            }
            let (gap, at) = self
                .first_rival(last)
                .expect("each gap of a group in conflict has a rival");
            let net = self.fixed.tasks[gap].net;
            outbid.push((last, GapFailure::Outbid { gap, net, at }));
        }
        for (gap, failure) in outbid {
            self.replace(gap, Err(failure));
        }
    }

    /// Gives a gap a path with fewer new pips, or a gap without one any path, while the others
    /// stay. This ends, because each step routes one gap more or lowers the number of new pips.
    fn shorten(&mut self) {
        let mut settled = vec![false; self.paths.len()];
        let mut is_changed = true;
        while is_changed {
            is_changed = false;
            for gap in 0..self.paths.len() {
                if settled[gap] {
                    continue;
                }
                match self.shorter_path(gap) {
                    Shorter::No { always } => settled[gap] = always,
                    Shorter::Path(path) => {
                        self.replace(gap, Ok(path));
                        is_changed = true;
                        for &other in &self.fixed.of_net[&self.fixed.tasks[gap].net] {
                            settled[other] = false;
                        }
                    }
                }
            }
        }
    }

    fn shorter_path(&self, gap: usize) -> Shorter {
        let new_pips = match &self.paths[gap] {
            Ok(path) => self.fixed.new_pips(gap, path, &self.demands),
            Err(GapFailure::Outbid { .. } | GapFailure::SelfConflict { .. }) => usize::MAX,
            Err(GapFailure::NoPath | GapFailure::Blocked { .. }) => {
                return Shorter::No { always: true }
            }
        };
        let is_shorter = |path: &Path| self.fixed.new_pips(gap, path, &self.demands) < new_pips;
        if let Ok(path) = self.fixed.find(gap, Space::OwnNet, &self.demands) {
            if !is_shorter(&path) {
                return Shorter::No { always: true };
            }
        }
        match self.fixed.find(gap, Space::BesideOthers, &self.demands) {
            Ok(path) if is_shorter(&path) => Shorter::Path(path),
            Ok(_) | Err(Unfound::NoPath) => Shorter::No { always: false },
            Err(Unfound::GaveUp { bit }) => {
                log::warn!("Gap {gap} may have a shorter path. The {MAX_PATHS} paths tried need both values of a bit, such as {bit:?}.");
                Shorter::No { always: false }
            }
        }
    }

    fn negotiable(&self, present_cost: f64) -> Space {
        Space::Negotiable {
            rival_cost: present_cost * self.cfg.present_cost_multiplier,
            history_cost: self.cfg.history_cost_multiplier,
        }
    }

    fn replace(&mut self, gap: usize, path: Result<Path, GapFailure>) {
        if let Ok(old) = &self.paths[gap] {
            self.demands.remove(gap, old);
        }
        if let Ok(new) = &path {
            self.demands.add(gap, new);
        }
        self.paths[gap] = path;
    }

    /// The gaps in conflict with the path of `gap`, each with what both need.
    fn rivals(&self, gap: usize) -> impl Iterator<Item = (usize, Contested)> + '_ {
        let path = self.paths[gap].as_ref().ok();
        let drivers = path.into_iter().flat_map(|path| &path.drivers);
        let of_nodes = drivers.flat_map(move |&(wire, driver)| {
            let rivals = self.demands.drivers.rivals(gap, wire, driver);
            rivals.map(move |rival| (rival, Contested::Node(wire)))
        });
        let bits = path.into_iter().flat_map(|path| &path.bits);
        let of_bits = bits.flat_map(move |&(bit, value)| {
            let rivals = self.demands.bits.rivals(gap, bit, value);
            rivals.map(move |rival| (rival, Contested::Bit(bit)))
        });
        of_nodes.chain(of_bits)
    }

    fn first_rival(&self, gap: usize) -> Option<(usize, Contested)> {
        self.rivals(gap).min_by_key(|&(rival, _)| rival)
    }
}
