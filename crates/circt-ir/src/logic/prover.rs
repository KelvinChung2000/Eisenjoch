use std::collections::BTreeSet;

use batsat::{lbool, Callbacks, ClauseKind, Lit, Solver, SolverInterface, SolverOpts, Var};
use rustc_hash::{FxHashMap, FxHashSet};

use super::responses::{Outputs, Table};
use super::{Gate, Literal, Network, NodeId};

/// The conflicts after which a proof gives up.
const CONFLICTS: u32 = 100;
/// The variables after which the solver starts afresh. It assigns all of them in
/// each proof that fails.
const VARIABLES: u32 = 500;
/// The gates that a proof for a LUT adds to the solver. The gates behind them can have any
/// value, which makes a proof fail but not wrong.
const CONE: usize = 128;

/// The values of the leaves that tell two nodes apart.
pub(super) type Counterexample = Vec<(NodeId, bool)>;

pub(super) enum Comparison {
    Equal,
    Different(Counterexample),
    Unknown,
}

pub(super) enum Resubstitute {
    /// The table of the function in terms of the new inputs.
    Function(Table),
    Different(Counterexample),
    Unknown,
}

pub(super) struct Prover {
    solver: Solver<Budget>,
    variables: FxHashMap<NodeId, Var>,
    /// The nodes whose clauses the solver has.
    constrained: FxHashSet<NodeId>,
    /// The variables that stand for leaves.
    leaves: Vec<(NodeId, Var)>,
    /// The memory of the clause that goes to the solver.
    clause: Vec<Lit>,
}

/// Stops the solver after [`CONFLICTS`] conflicts.
#[derive(Default)]
struct Budget {
    conflicts: u32,
}

impl Callbacks for Budget {
    fn on_start(&mut self) {
        self.conflicts = 0;
    }

    fn on_new_clause(&mut self, _: &[Lit], kind: ClauseKind) {
        self.conflicts += u32::from(kind == ClauseKind::Learnt);
    }

    fn stop(&self) -> bool {
        self.conflicts > CONFLICTS
    }
}

impl Default for Prover {
    fn default() -> Self {
        Self {
            solver: Solver::new(SolverOpts::default(), Budget::default()),
            variables: FxHashMap::default(),
            constrained: FxHashSet::default(),
            leaves: Vec::new(),
            clause: Vec::new(),
        }
    }
}

impl Prover {
    pub(super) fn compare(&mut self, network: &Network, one: NodeId, other: Literal) -> Comparison {
        if self.solver.num_vars() > VARIABLES {
            *self = Self::default();
        }
        let one = self.literal(network, one.literal());
        let other = self.literal(network, other);
        for assumptions in [[one, !other], [!one, other]] {
            let result = self.solver.solve_limited(&assumptions);
            if result == lbool::TRUE {
                return Comparison::Different(self.counterexample());
            }
            if result != lbool::FALSE {
                return Comparison::Unknown;
            }
        }
        Comparison::Equal
    }

    /// Finds the function that gives `id` from `inputs`. `outputs` is what some patterns
    /// say about it.
    pub(super) fn resubstitute(
        &mut self,
        network: &Network,
        id: NodeId,
        inputs: &[NodeId],
        mut outputs: Outputs,
    ) -> Resubstitute {
        if self.solver.num_vars() > VARIABLES {
            *self = Self::default();
        }
        let is_whole = self.define(network, id, inputs);
        let output = self.known(id.literal());
        let inputs = inputs.iter().map(|input| self.known(input.literal()));
        let inputs: Vec<_> = inputs.collect();
        let is_wrong = Lit::new(self.solver.new_var_default(), true);
        for index in 0..1 << inputs.len() {
            for value in [false, true] {
                if outputs.has(index, value) {
                    self.exclude(is_wrong, output, &inputs, index, value);
                }
            }
        }
        let result = loop {
            let result = self.solver.solve_limited(&[is_wrong]);
            if result == lbool::FALSE {
                break Resubstitute::Function(outputs.ones());
            }
            if result != lbool::TRUE {
                break Resubstitute::Unknown;
            }
            let value = |literal: &Lit| self.solver.value_lit(*literal) == lbool::TRUE;
            let bits = inputs.iter().enumerate();
            let index = bits.fold(0, |index, (place, input)| {
                index | usize::from(value(input)) << place
            });
            let value = value(&output);
            if outputs.has(index, !value) {
                break match is_whole {
                    true => Resubstitute::Different(self.counterexample()),
                    false => Resubstitute::Unknown,
                };
            }
            outputs.insert(index, value);
            self.exclude(is_wrong, output, &inputs, index, value);
        };
        self.add([!is_wrong]);
        result
    }

    /// Rules out that `output` has the value for one combination of the inputs.
    fn exclude(&mut self, is_wrong: Lit, output: Lit, inputs: &[Lit], index: usize, value: bool) {
        self.clause.clear();
        self.clause.push(!is_wrong);
        self.clause.push(if value { !output } else { output });
        let inputs = inputs.iter().enumerate();
        let inputs = inputs.map(|(place, input)| match index >> place & 1 {
            0 => *input,
            _ => !*input,
        });
        self.clause.extend(inputs);
        self.solver.add_clause_reuse(&mut self.clause);
    }

    fn counterexample(&self) -> Counterexample {
        let leaves = self.leaves.iter();
        let leaves =
            leaves.map(|(id, variable)| (*id, self.solver.value_var(*variable) == lbool::TRUE));
        leaves.collect()
    }

    /// The literal of the solver, after the clauses of the logic behind it.
    fn literal(&mut self, network: &Network, literal: Literal) -> Lit {
        let mut pending = vec![literal.node()];
        while let Some(id) = pending.pop() {
            if self.constrained.contains(&id) {
                continue;
            }
            let gate = network.gate(id);
            let inputs = gate.into_iter().flat_map(Gate::inputs);
            let first = pending.len();
            pending.push(id);
            pending.extend(inputs.filter(|input| !self.constrained.contains(input)));
            if pending.len() > first + 1 {
                continue;
            }
            pending.pop();
            self.add_node(id);
            self.constrain(network, id);
        }
        self.known(literal)
    }

    /// Adds the clauses of the gates near `id` and `inputs`. Returns whether these are all
    /// gates behind them. The others can have any value.
    fn define(&mut self, network: &Network, id: NodeId, inputs: &[NodeId]) -> bool {
        let mut pending: BTreeSet<_> = inputs.iter().copied().collect();
        pending.insert(id);
        let mut gates = 0;
        let mut is_whole = true;
        while let Some(id) = pending.pop_last() {
            self.add_node(id);
            if self.constrained.contains(&id) {
                pending.extend(network.gate(id).into_iter().flat_map(Gate::inputs));
                continue;
            }
            if network.gate(id).is_some() {
                if gates == CONE {
                    is_whole = false;
                    continue;
                }
                gates += 1;
            }
            for input in network.gate(id).into_iter().flat_map(Gate::inputs) {
                self.add_node(input);
                pending.insert(input);
            }
            self.constrain(network, id);
        }
        is_whole
    }

    fn add_node(&mut self, id: NodeId) {
        if !self.variables.contains_key(&id) {
            let variable = self.solver.new_var_default();
            self.variables.insert(id, variable);
        }
    }

    /// Adds the clauses that give a node its value from its inputs.
    fn constrain(&mut self, network: &Network, id: NodeId) {
        self.constrained.insert(id);
        let variable = self.variables[&id];
        let output = Lit::new(variable, true);
        match network.gate(id) {
            Some(Gate::And(inputs)) => {
                let [left, right] = inputs.map(|input| self.known(input));
                self.add([!output, left]);
                self.add([!output, right]);
                self.add([output, !left, !right]);
            }
            Some(Gate::Xor(inputs)) => {
                let [left, right] = inputs.map(|input| self.known(input.literal()));
                self.add([!output, left, right]);
                self.add([!output, !left, !right]);
                self.add([output, !left, right]);
                self.add([output, left, !right]);
            }
            None => {
                self.leaves.push((id, variable));
                if id == Literal::FALSE.node() {
                    self.add([!output]);
                }
            }
        }
    }

    fn add<const LITERALS: usize>(&mut self, clause: [Lit; LITERALS]) {
        self.clause.clear();
        self.clause.extend(clause);
        self.solver.add_clause_reuse(&mut self.clause);
    }

    fn known(&self, literal: Literal) -> Lit {
        Lit::new(self.variables[&literal.node()], !literal.is_inverted())
    }
}
