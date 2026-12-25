use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use num_bigint::BigUint;

use crate::estimate::bits;
use crate::ffi::Api;
use crate::known_bits::constant;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{
    rewrite_greedily, rewrite_module, Replacement, RewritePattern, Rewriter, Root,
};
use crate::target::TargetCosts;
use crate::view::{HwModule, OpKind};

/// A case table often gives one value for many cases. The value then needs only
/// one place in the multiplexer, behind a single bit that covers all its cases.
#[derive(Clone)]
pub(super) struct SelectOnce {
    costs: Arc<dyn TargetCosts>,
}

impl Pass for SelectOnce {
    type Unit<'m> = HwModule<'m>;

    const NAME: &'static str = "select-once";
    const SUMMARY: &'static str = "Select each distinct value of a case table once";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            costs: setup.costs(),
        })
    }

    fn run(&self, module: HwModule<'_>) -> Result<(), PassFailure> {
        rewrite_greedily(module, &[&Lookup])?;
        let trees = worthwhile_trees(&*self.costs, module);
        rewrite_module(module, |rewriter| {
            for tree in trees {
                let root = tree.muxes[0];
                rewriter.insert_before(root, root);
                let value = tree.select_once(rewriter);
                unsafe { rewriter.replace(root, value) };
            }
        });
        Ok(())
    }
}

/// A lookup in an array of values becomes a tree of muxes.
struct Lookup;

impl RewritePattern for Lookup {
    fn roots(&self) -> &'static [Root] {
        &[Root::ArrayGet]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
    ) -> Option<Vec<Replacement<'m>>> {
        let [array, index] = root.operands()[..] else {
            unreachable!("an array lookup has an array and an index");
        };
        let array = array.defining_operation(root.api)?;
        if OpKind::read(array)? != OpKind::ArrayCreate {
            return None;
        }
        let mut elements = array.operands();
        elements.reverse();
        Some(vec![Replacement {
            operation: root,
            value: element(rewriter, &elements, index),
        }])
    }
}

/// The element at `index`, where the first element has index zero.
fn element<'m>(rewriter: &Rewriter<'m>, elements: &[Value<'m>], index: Value<'m>) -> Value<'m> {
    if elements.iter().all(|element| *element == elements[0]) {
        return elements[0];
    }
    let half = elements.len().next_power_of_two() / 2;
    let (low, high) = elements.split_at(half);
    let when_false = element(rewriter, low, index);
    let when_true = element(rewriter, high, index);
    if when_true == when_false {
        return when_true;
    }
    let bit = rewriter.extract(index, half.trailing_zeros(), 1);
    rewriter.mux(bit, when_true, when_false)
}

/// Muxes that only the first one of them makes visible, each after its readers.
struct Tree<'m> {
    muxes: Vec<Operation<'m>>,
}

impl<'m> Tree<'m> {
    fn below(root: Operation<'m>) -> Self {
        let api = root.api;
        let mut muxes = vec![root];
        let mut reads: HashMap<Value<'m>, usize> = HashMap::new();
        let mut next = 0;
        while let Some(mux) = muxes.get(next).copied() {
            next += 1;
            for arm in arms(mux) {
                let count = reads.entry(arm).or_default();
                *count += 1;
                if *count == arm.users(api).count() {
                    muxes.extend(as_mux(api, arm));
                }
            }
        }
        Self { muxes }
    }

    /// The values that the tree chooses from, each with the number of its places.
    fn leaves(&self) -> Vec<(Value<'m>, usize)> {
        let inner: HashSet<_> = self.muxes.iter().map(|mux| mux.results()[0]).collect();
        let mut leaves: Vec<(Value<'m>, usize)> = Vec::new();
        let mut index = HashMap::new();
        for leaf in self.muxes.iter().flat_map(|mux| arms(*mux)) {
            if !inner.contains(&leaf) {
                let at = *index.entry(leaf).or_insert(leaves.len());
                if at == leaves.len() {
                    leaves.push((leaf, 0));
                }
                leaves[at].1 += 1;
            }
        }
        leaves
    }

    fn is_worthwhile(&self, costs: &dyn TargetCosts) -> bool {
        let api = self.muxes[0].api;
        let width = bits(api, self.muxes[0].results()[0]);
        let leaves = self.leaves();
        if leaves
            .iter()
            .all(|(leaf, _)| constant(api, *leaf).is_some())
        {
            return false;
        }
        let muxes = self.muxes.len() as u64;
        let choices = leaves.len() as u64 - 1;
        let once = costs.choices(width, choices).sites + costs.gates(1, choices * muxes).sites;
        2 * leaves.len() <= self.muxes.len() + 1 && once < costs.choices(width, muxes).sites
    }

    fn select_once(&self, rewriter: &Rewriter<'m>) -> Value<'m> {
        let leaves = self.leaves();
        let (most_common, _) = leaves
            .iter()
            .copied()
            .max_by_key(|(_, places)| *places)
            .expect("a mux has arms");
        leaves
            .into_iter()
            .map(|(leaf, _)| leaf)
            .filter(|leaf| *leaf != most_common)
            .fold(most_common, |others, leaf| {
                rewriter.mux(self.selects(rewriter, leaf), leaf, others)
            })
    }

    /// Whether the tree chooses `leaf`.
    fn selects(&self, rewriter: &Rewriter<'m>, leaf: Value<'m>) -> Value<'m> {
        let [no, yes] = [0_u8, 1].map(|bit| rewriter.constant(1, &BigUint::from(bit)));
        let mut chosen = HashMap::new();
        for mux in self.muxes.iter().rev() {
            let [when_true, when_false] = arms(*mux).map(|arm| match chosen.get(&arm) {
                Some(bit) => *bit,
                None if arm == leaf => yes,
                None => no,
            });
            let bit = if when_true == when_false {
                when_true
            } else {
                rewriter.mux(mux.operands()[0], when_true, when_false)
            };
            chosen.insert(mux.results()[0], bit);
        }
        chosen[&self.muxes[0].results()[0]]
    }
}

fn arms(mux: Operation<'_>) -> [Value<'_>; 2] {
    let operands = mux.operands();
    [operands[1], operands[2]]
}

fn as_mux<'m>(api: &'static Api, value: Value<'m>) -> Option<Operation<'m>> {
    value
        .defining_operation(api)
        .filter(|operation| OpKind::read(*operation) == Some(OpKind::Mux))
}

/// Disjoint trees, each before the trees that it chooses from.
fn worthwhile_trees<'m>(costs: &dyn TargetCosts, module: HwModule<'m>) -> Vec<Tree<'m>> {
    let mut covered = HashSet::new();
    let mut trees = Vec::new();
    for mux in muxes_after_readers(module) {
        if covered.contains(&mux.results()[0]) {
            continue;
        }
        let tree = Tree::below(mux);
        if tree.is_worthwhile(costs) {
            covered.extend(tree.muxes.iter().map(|mux| mux.results()[0]));
            trees.push(tree);
        }
    }
    trees
}

fn muxes_after_readers<'m>(module: HwModule<'m>) -> Vec<Operation<'m>> {
    let api = module.operation().api;
    let mut visited = HashSet::new();
    let mut ordered = Vec::new();
    for operation in module.operation().body() {
        let mut enter =
            |value: Value<'m>| as_mux(api, value).filter(|mux| visited.insert(mux.results()[0]));
        let start = operation.results().first().copied().and_then(&mut enter);
        let mut stack: Vec<_> = start
            .into_iter()
            .map(|mux| (mux, arms(mux).to_vec()))
            .collect();
        while let Some((mux, pending)) = stack.last_mut() {
            match pending.pop() {
                Some(arm) => stack.extend(enter(arm).map(|mux| (mux, arms(mux).to_vec()))),
                None => {
                    ordered.push(*mux);
                    stack.pop();
                }
            }
        }
    }
    ordered.reverse();
    ordered
}
