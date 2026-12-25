mod cells;
mod chains;
mod design;
mod draft;
mod library;
mod template;
pub(super) mod term;
mod trunk;

use std::collections::{HashMap, HashSet};

pub(super) use design::{Behind, Design, Load, Shown, Taken, ZERO};
use design::{Computed, Levels, Want};
use draft::{ChainSource, Draft, Scene};
pub(super) use library::{Anchor, Pattern, PatternId};
pub(super) use template::{PrototypeBit, Template, NEXT, PREVIOUS};
use trunk::{Climber, Trunk};

use super::pins::Data;
use crate::description::RegisterNode;
use crate::operation::{Operation, Value};
use crate::wiring::Bit;

/// Finds cells for the operators of a module. Each match starts at an operator of the
/// design and grows from there, first to the output of the cell and then to its inputs.
pub(super) struct Matcher<'a, 'd, 'm> {
    patterns: &'a [Pattern<'d>],
    design: Design<'m>,
    /// The operators that a cell computes, or that one may take in later.
    claimed: HashSet<Value<'m>>,
    sites: Vec<Site<'d, 'm>>,
}

/// An operator with the way from it to the output of its cell. The way to the inputs
/// is open until all cells have an output.
struct Site<'d, 'm> {
    name: String,
    pattern: PatternId,
    anchor: Operation<'m>,
    wants: Vec<Vec<Want<'m>>>,
    /// The operators behind the anchor and in front of it that the cell computes.
    followers: Vec<Operation<'m>>,
    covered: Vec<Value<'m>>,
    trunk: Trunk<'d, 'm>,
}

impl<'a, 'd, 'm> Matcher<'a, 'd, 'm> {
    /// `reserved` are the operators that only some matches may take in, as followers.
    pub(super) fn new(
        patterns: &'a [Pattern<'d>],
        design: Design<'m>,
        reserved: impl IntoIterator<Item = Operation<'m>>,
    ) -> Self {
        let claimed = reserved.into_iter();
        Self {
            patterns,
            design,
            claimed: claimed.map(|operation| operation.results()[0]).collect(),
            sites: Vec::new(),
        }
    }

    /// Finds a cell `name` for `anchor`, which can take in the `followers` behind it.
    /// Returns `false` if no configuration of the cell fits.
    pub(super) fn place(
        &mut self,
        id: PatternId,
        name: &str,
        anchor: Operation<'m>,
        followers: &[Operation<'m>],
    ) -> bool {
        let result = anchor.results()[0];
        if self.claimed.contains(&result) {
            return true;
        }
        let pattern = &self.patterns[id.0];
        let Anchor { node, operator } = pattern.start();
        let width = pattern.datapath.width(node);
        let Some(Computed { shown, operands }) =
            Computed::read(self.design.api, anchor, operator, width)
        else {
            return false;
        };
        let climber = Climber {
            pattern,
            design: &self.design,
            followers,
        };
        let is_claimed = |value| value == result || self.claimed.contains(&value);
        let found = climber.trunks(shown).into_iter().find_map(|group| {
            let completed = group.into_iter().filter_map(|trunk| {
                let draft = self.complete(
                    pattern,
                    &trunk,
                    &operands,
                    &is_claimed,
                    ChainSource::Unknown,
                )?;
                Some((draft, trunk))
            });
            completed.reduce(|best, next| match next.0.score() > best.0.score() {
                true => next,
                false => best,
            })
        });
        let Some((draft, trunk)) = found else {
            return false;
        };
        let taken = &followers[..trunk.followers];
        self.claimed.insert(result);
        self.claimed.extend(&draft.covered);
        self.design.taken.extend(&trunk.taken);
        self.sites.push(Site {
            name: name.to_owned(),
            pattern: id,
            anchor,
            wants: operands,
            followers: taken.to_vec(),
            covered: draft.covered,
            trunk,
        });
        true
    }

    fn complete(
        &self,
        pattern: &Pattern<'d>,
        trunk: &Trunk<'d, 'm>,
        wants: &[Vec<Want<'m>>],
        is_claimed: &dyn Fn(Value<'m>) -> bool,
        chain: ChainSource<'_, 'm>,
    ) -> Option<Draft<'d, 'm>> {
        let scene = Scene {
            pattern,
            design: &self.design,
            known: &trunk.known,
            own: &trunk.taken,
            is_claimed,
            chain,
        };
        let Anchor { node, operator } = pattern.start();
        let operands = pattern.datapath.node(node).words();
        let draft = trunk.draft.clone();
        draft.assign(&scene, operator, operands, wants)
    }

    /// Whether the operands of the anchor can have these bits, in this order.
    pub(super) fn accepts(
        pattern: &'a Pattern<'d>,
        design: &'a Design<'m>,
        operands: &[Vec<Bit<'m>>],
    ) -> bool {
        let scene = Scene {
            pattern,
            design,
            known: &HashMap::new(),
            own: &Taken::default(),
            is_claimed: &|_| true,
            chain: ChainSource::Unknown,
        };
        let words = pattern.datapath.node(pattern.start().node).words();
        let mut draft = Draft::new(pattern);
        let mut pairs = words.iter().zip(operands);
        let fits = pairs.all(|(word, operand)| {
            let wants = operand.iter().map(|bit| Some(Data::Bit(*bit)));
            draft.want(word, &wants.collect::<Vec<_>>(), false)
        });
        fits && draft.complete(&scene).is_some()
    }

    /// Whether registers of the cell can have these pins together, and zero before the
    /// first clock edge and after a reset.
    pub(super) fn holds_zeros<'l>(
        pattern: &Pattern<'d>,
        registers: impl IntoIterator<Item = (&'d RegisterNode, &'l Load<'m>)>,
    ) -> bool
    where
        'm: 'l,
    {
        let mut draft = Draft::new(pattern);
        registers.into_iter().all(|(register, load)| {
            let zero = Levels {
                start: Some(false),
                reset: load.reset.as_ref().map(|_| false),
            };
            let levels = (0..register.data.len()).map(|index| (index, zero));
            draft.load(register, load, levels)
        })
    }
}
