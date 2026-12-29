use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::Range;

use rustc_hash::FxHashMap;

use super::{Literal, Network};

/// The number of inputs that a function can have.
pub(super) const INPUTS: usize = 6;

/// The splits of a function that the search follows.
const SPLITS: usize = 3;

const VALUES: [u64; INPUTS] = [
    0xaaaa_aaaa_aaaa_aaaa,
    0xcccc_cccc_cccc_cccc,
    0xf0f0_f0f0_f0f0_f0f0,
    0xff00_ff00_ff00_ff00,
    0xffff_0000_ffff_0000,
    0xffff_ffff_0000_0000,
];

/// A function as its table. The inputs are the bits of the index.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Function(u64);

impl Function {
    pub(super) fn input(input: usize) -> Self {
        Self(VALUES[input])
    }

    pub(super) fn and(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    pub(super) fn xor(self, other: Self) -> Self {
        Self(self.0 ^ other.0)
    }

    pub(super) fn inverted_if(self, inverted: bool) -> Self {
        Self(if inverted { !self.0 } else { self.0 })
    }

    fn or(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// The function where `input` is one of the constants.
    fn when(self, input: usize, value: bool) -> Self {
        let shift = 1 << input;
        Self(if value {
            let kept = self.0 & VALUES[input];
            kept | kept >> shift
        } else {
            let kept = self.0 & !VALUES[input];
            kept | kept << shift
        })
    }

    /// The function where `input` takes the value of another function.
    fn with(self, input: usize, value: Self) -> Self {
        let when_true = self.when(input, true).and(value);
        when_true.or(self.when(input, false).without(value))
    }

    fn depends_on(self, input: usize) -> bool {
        self.when(input, false) != self.when(input, true)
    }

    fn support(self) -> impl Iterator<Item = usize> + Clone {
        (0..INPUTS).filter(move |input| self.depends_on(*input))
    }

    pub(super) fn term(self) -> Term {
        let inverted = self.0 & 1 == 1;
        Term {
            function: self.inverted_if(inverted),
            inverted,
        }
    }
}

/// A function that gives zero for zeros, or the complement of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Term {
    pub(super) function: Function,
    pub(super) inverted: bool,
}

impl Term {
    fn whole(self) -> Function {
        self.function.inverted_if(self.inverted)
    }
}

/// The last step of a function that gives zero for zeros.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Recipe {
    Zero,
    Input(usize),
    And([Term; 2]),
    Or([Term; 2]),
    Xor([Function; 2]),
}

impl Recipe {
    fn and(left: Function, right: Function) -> Self {
        Self::And([left.term(), right.term()])
    }

    fn or(left: Function, right: Function) -> Self {
        Self::Or([left.term(), right.term()])
    }

    fn xor(left: Function, right: Function) -> Self {
        Self::Xor([left, right].map(|side| side.term().function))
    }

    /// The recipe of the function where `input` takes the value of another one.
    fn with(self, input: usize, value: Function) -> Self {
        let side = |function: Function| function.with(input, value);
        match self {
            Self::Zero => Self::Zero,
            Self::Input(_) => unreachable!("a pair of inputs has a recipe of its own"),
            Self::And(sides) => {
                let [left, right] = sides.map(|term| side(term.whole()));
                Self::and(left, right)
            }
            Self::Or(sides) => {
                let [left, right] = sides.map(|term| side(term.whole()));
                Self::or(left, right)
            }
            Self::Xor([left, right]) => Self::xor(side(left), side(right)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Join {
    And,
    Or,
    Xor,
}

impl Network {
    pub(super) fn joined(&mut self, join: Join, left: Literal, right: Literal) -> Literal {
        match join {
            Join::And => self.and(left, right),
            Join::Or => self.or(left, right),
            Join::Xor => self.xor(left, right),
        }
    }
}

/// What a gate of a plan reads: a place of the plan or its complement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Side {
    pub(super) place: usize,
    pub(super) inverted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Step {
    pub(super) join: Join,
    pub(super) sides: [Side; 2],
}

/// The gates of a function. The inputs take the first places, then comes zero and then
/// each step after those that it reads.
#[derive(Debug)]
pub(super) struct Plan {
    pub(super) steps: Vec<Step>,
    /// The place of the function.
    pub(super) output: usize,
}

impl Plan {
    /// Joins `inputs` step by step. Returns the literal of the function.
    pub(super) fn build(
        &self,
        inputs: impl IntoIterator<Item = Literal>,
        mut join: impl FnMut(Join, Literal, Literal) -> Literal,
    ) -> Literal {
        let mut places: Vec<_> = inputs.into_iter().collect();
        places.resize(INPUTS + 1, Literal::FALSE);
        for step in &self.steps {
            let sides = step.sides;
            let [left, right] = sides.map(|side| places[side.place].inverted_if(side.inverted));
            places.push(join(step.join, left, right));
        }
        places[self.output]
    }
}

/// The index of a plan in its cookbook.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PlanId(usize);

/// Gates for functions, with few gates in each tree. It keeps what it found.
#[derive(Default)]
pub(super) struct Cookbook {
    best: FxHashMap<Function, (Recipe, u32)>,
    plans: Vec<Plan>,
    choices: FxHashMap<Function, Range<usize>>,
    balanced: FxHashMap<Function, PlanId>,
}

/// The gates of a plan so far, where each place has its function and its depth.
struct Levels {
    places: Vec<(Function, u32)>,
    steps: Vec<Step>,
}

impl Cookbook {
    pub(super) fn plan(&self, id: PlanId) -> &Plan {
        &self.plans[id.0]
    }

    /// Adds the gates of a table to the network. The inputs are the bits of the index, and
    /// the table does not depend on further ones.
    pub(super) fn gates(
        &mut self,
        network: &mut Network,
        table: &[u64],
        inputs: &[Literal],
    ) -> Literal {
        if let [word] = table {
            let Term { function, inverted } = Function(*word).term();
            let plan = self.choices(function).next();
            let plan = self.plan(plan.expect("each function has a plan"));
            let inputs = inputs.iter().copied().take(INPUTS);
            let output = plan.build(inputs, |join, left, right| {
                network.joined(join, left, right)
            });
            return output.inverted_if(inverted);
        }
        let (low, high) = table.split_at(table.len() / 2);
        let when_false = self.gates(network, low, inputs);
        let select = INPUTS + low.len().ilog2() as usize;
        let Some(select) = inputs.get(select) else {
            return when_false;
        };
        let when_true = self.gates(network, high, inputs);
        network.mux(*select, when_true, when_false)
    }

    /// The plans to try for a function that gives zero for zeros. They differ in the last
    /// step, and the one with the smallest tree comes first.
    pub(super) fn choices(&mut self, function: Function) -> impl Iterator<Item = PlanId> {
        let known = self.choices.get(&function).cloned();
        let choices = known.unwrap_or_else(|| self.add_choices(function));
        choices.map(PlanId)
    }

    fn add_choices(&mut self, function: Function) -> Range<usize> {
        let first = self.plans.len();
        let (best, _) = self.solve(function);
        self.add_plan(function, best);
        if forced(function).is_none() {
            for recipe in splits(function) {
                if recipe != best {
                    self.add_plan(function, recipe);
                }
            }
        }
        let choices = first..self.plans.len();
        self.choices.insert(function, choices.clone());
        choices
    }

    /// The plan with the smallest tree, where equal gates in a row become a balanced tree.
    pub(super) fn balanced(&mut self, function: Function) -> PlanId {
        if let Some(known) = self.balanced.get(&function) {
            return *known;
        }
        let inputs = (0..INPUTS).map(Function::input);
        let places = inputs.chain([Function(0)]).map(|function| (function, 0));
        let mut levels = Levels {
            places: places.collect(),
            steps: Vec::new(),
        };
        let output = self.add_levels(function, &mut levels);
        let plan = PlanId(self.plans.len());
        self.plans.push(Plan {
            steps: levels.steps,
            output,
        });
        self.balanced.insert(function, plan);
        plan
    }

    /// Returns the place of `function`.
    fn add_levels(&mut self, function: Function, levels: &mut Levels) -> usize {
        let mut places = levels.places.iter();
        if let Some(place) = places.position(|(known, _)| *known == function) {
            return place;
        }
        let join = match self.solve(function).0 {
            Recipe::Zero | Recipe::Input(_) => unreachable!("a plan starts with these places"),
            Recipe::And(_) => Join::And,
            Recipe::Or(_) => Join::Or,
            Recipe::Xor(_) => Join::Xor,
        };
        let whole = Term {
            function,
            inverted: false,
        };
        let mut terms = Vec::new();
        self.flatten(join, whole, &mut terms);
        let sides = terms.into_iter().map(|term| {
            let place = self.add_levels(term.function, levels);
            Reverse((levels.places[place].1, place, term.inverted))
        });
        let mut pending: BinaryHeap<_> = sides.collect();
        loop {
            let Reverse((_, place, inverted)) = pending.pop().expect("a gate has inputs");
            let Some(Reverse((depth, other, other_inverted))) = pending.pop() else {
                return place;
            };
            let sides = [(place, inverted), (other, other_inverted)];
            let [left, right] =
                sides.map(|(place, inverted)| levels.places[place].0.inverted_if(inverted));
            let joined = match join {
                Join::And => left.and(right),
                Join::Or => left.or(right),
                Join::Xor => left.xor(right),
            };
            levels.steps.push(Step {
                join,
                sides: sides.map(|(place, inverted)| Side { place, inverted }),
            });
            levels.places.push((joined, depth + 1));
            pending.push(Reverse((depth + 1, levels.places.len() - 1, false)));
        }
    }

    /// Adds the terms that `join` combines to `term`.
    fn flatten(&mut self, join: Join, term: Term, terms: &mut Vec<Term>) {
        let sides = match (join, self.solve(term.function).0) {
            (Join::And, Recipe::And(sides)) | (Join::Or, Recipe::Or(sides)) if !term.inverted => {
                sides
            }
            (Join::And, Recipe::Or(sides)) | (Join::Or, Recipe::And(sides)) if term.inverted => {
                sides.map(|side| Term {
                    inverted: !side.inverted,
                    ..side
                })
            }
            (Join::Xor, Recipe::Xor(sides)) => sides.map(Function::term),
            _ => return terms.push(term),
        };
        for side in sides {
            self.flatten(join, side, terms);
        }
    }

    fn add_plan(&mut self, function: Function, recipe: Recipe) {
        let mut known: Vec<_> = (0..INPUTS).map(Function::input).collect();
        known.push(Function(0));
        let mut steps = Vec::new();
        let output = self.add_steps(function, recipe, &mut known, &mut steps);
        self.plans.push(Plan { steps, output });
    }

    /// Returns the place of `function`. `known` has the function of each place.
    fn add_steps(
        &mut self,
        function: Function,
        recipe: Recipe,
        known: &mut Vec<Function>,
        steps: &mut Vec<Step>,
    ) -> usize {
        if let Some(place) = known.iter().position(|known| *known == function) {
            return place;
        }
        let (join, terms) = match recipe {
            Recipe::Zero | Recipe::Input(_) => unreachable!("a plan starts with these places"),
            Recipe::And(terms) => (Join::And, terms),
            Recipe::Or(terms) => (Join::Or, terms),
            Recipe::Xor(functions) => (Join::Xor, functions.map(Function::term)),
        };
        let sides = terms.map(|term| {
            let (recipe, _) = self.solve(term.function);
            Side {
                place: self.add_steps(term.function, recipe, known, steps),
                inverted: term.inverted,
            }
        });
        steps.push(Step { join, sides });
        known.push(function);
        known.len() - 1
    }

    fn solve(&mut self, function: Function) -> (Recipe, u32) {
        if let Some(solved) = self.best.get(&function) {
            return *solved;
        }
        let solved = match forced(function) {
            Some(recipe) => (recipe, self.cost(recipe)),
            None => promising(splits(function))
                .into_iter()
                .map(|recipe| (recipe, self.cost(recipe)))
                .min_by_key(|(_, cost)| *cost)
                .expect("a function of three inputs has a split for each of them"),
        };
        self.best.insert(function, solved);
        solved
    }

    fn cost(&mut self, recipe: Recipe) -> u32 {
        match recipe {
            Recipe::Zero | Recipe::Input(_) => 0,
            Recipe::And(sides) | Recipe::Or(sides) => {
                let [left, right] = sides.map(|term| self.solve(term.function).1);
                left + right + 1
            }
            Recipe::Xor(sides) => {
                let [left, right] = sides.map(|function| self.solve(function).1);
                left + right + 1
            }
        }
    }
}

/// The recipe of a function where one input, or a gate of two inputs, splits off.
/// No tree without it is smaller.
fn forced(function: Function) -> Option<Recipe> {
    let support = function.support();
    let Some(first) = support.clone().next() else {
        return Some(Recipe::Zero);
    };
    if function == Function::input(first) {
        return Some(Recipe::Input(first));
    }
    let zero = Function(0);
    let one = Function(u64::MAX);
    for input in support.clone() {
        let value = Function::input(input);
        let not = value.inverted_if(true);
        let [low, high] = [false, true].map(|bit| function.when(input, bit));
        if low == zero {
            return Some(Recipe::and(value, high));
        }
        if high == zero {
            return Some(Recipe::and(not, low));
        }
        if low == one {
            return Some(Recipe::or(not, high));
        }
        if high == one {
            return Some(Recipe::or(value, low));
        }
        if low == high.inverted_if(true) {
            return Some(Recipe::xor(value, low));
        }
    }
    for left in support.clone() {
        for right in support.clone().filter(|right| *right > left) {
            if let Some((gate, inner)) = shared_gate(function, left, right) {
                return Some(if let Some(recipe) = forced(inner.term().function) {
                    recipe.with(left, gate)
                } else {
                    let split = splits(inner).swap_remove(0);
                    split.with(left, gate)
                });
            }
        }
    }
    None
}

/// The gate through which alone `function` reads the two inputs, and the function
/// that has the output of the gate in the place of `left`.
fn shared_gate(function: Function, left: usize, right: usize) -> Option<(Function, Function)> {
    let rows = [false, true].map(|bit| function.when(left, bit));
    let [[both_low, only_right], [only_left, both_high]] =
        rows.map(|row| [false, true].map(|bit| row.when(right, bit)));
    let one = Function::input(left);
    let other = Function::input(right);
    let (gate, open, closed) = if both_low == only_right && both_low == only_left {
        (one.and(other), both_high, both_low)
    } else if both_low == only_right && both_low == both_high {
        (one.without(other), only_left, both_low)
    } else if both_low == only_left && both_low == both_high {
        (other.without(one), only_right, both_low)
    } else if only_right == only_left && only_left == both_high {
        (one.or(other), both_high, both_low)
    } else if both_low == both_high && only_left == only_right {
        (one.xor(other), only_left, both_low)
    } else {
        return None;
    };
    Some((gate, open.and(one).or(closed.without(one))))
}

/// The splits whose sides read the fewest inputs. The others rarely lead to a smaller
/// tree, and large functions have too many of them to try all.
fn promising(mut splits: Vec<Recipe>) -> Vec<Recipe> {
    let reads = |function: Function| function.support().count();
    splits.sort_by_key(|recipe| match recipe {
        Recipe::Zero | Recipe::Input(_) => 0,
        Recipe::And(sides) | Recipe::Or(sides) => {
            sides.map(|term| reads(term.function)).iter().sum()
        }
        Recipe::Xor(sides) => sides.map(reads).iter().sum(),
    });
    splits.truncate(SPLITS);
    splits
}

/// The ways to split a function by one of its inputs.
fn splits(function: Function) -> Vec<Recipe> {
    let mut splits = Vec::new();
    for input in function.support() {
        let value = Function::input(input);
        let [low, high] = [false, true].map(|bit| function.when(input, bit));
        if low.without(high) == Function(0) {
            splits.push(Recipe::or(low, value.and(high)));
            splits.push(Recipe::or(low, value.and(high.without(low))));
            splits.push(Recipe::and(high, value.or(low)));
        } else if high.without(low) == Function(0) {
            splits.push(Recipe::or(high, low.without(value)));
            splits.push(Recipe::or(high, low.without(high).without(value)));
            splits.push(Recipe::and(low, high.or(value.inverted_if(true))));
        } else {
            splits.push(Recipe::or(value.and(high), low.without(value)));
            splits.push(Recipe::xor(low, value.and(low.xor(high))));
            splits.push(Recipe::xor(high, low.xor(high).without(value)));
        }
    }
    splits
}
