use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::target::TargetCosts;
use crate::view::{
    HwModule, Memory, MemoryRead, MemoryWrite, OpKind, ReadUnderWrite, Register, Type,
    WriteUnderWrite,
};

const MAX_EXPANSIONS_PER_NODE: usize = 4;

#[derive(Clone)]
pub(crate) struct RecoverMemories;

impl Pass for RecoverMemories {
    type Unit<'m> = HwModule<'m>;

    const NAME: &'static str = "recover-memories";
    const SUMMARY: &'static str = "Turn array registers that behave as RAMs into memories";

    fn new(_: Arc<dyn TargetCosts>) -> Self {
        Self
    }

    fn run(&self, module: HwModule<'_>) -> Result<(), PassFailure> {
        let registers: Vec<_> = module
            .operation()
            .body()
            .filter(|operation| matches!(OpKind::read(*operation), Some(OpKind::Register(_))))
            .collect();
        rewrite_module(module, |rewriter| {
            for ram in registers.into_iter().filter_map(Ram::read) {
                ram.rewrite(rewriter);
            }
        });
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Literal<'m> {
    value: Value<'m>,
    polarity: bool,
}

struct Write<'m> {
    guard: Vec<Literal<'m>>,
    address: Value<'m>,
    data: Value<'m>,
    origin: Operation<'m>,
}

struct Ram<'m> {
    register: Operation<'m>,
    clock: Value<'m>,
    memory: Memory<'m>,
    reads: Vec<Operation<'m>>,
    writes: Vec<Write<'m>>,
    tree: WriteTree<'m>,
}

type Position = usize;

const REGISTER: Position = 0;

#[derive(Clone, Copy)]
enum Step<'m> {
    Inject {
        state: Value<'m>,
        address: Value<'m>,
        data: Value<'m>,
    },
    Select {
        condition: Value<'m>,
        when_true: Value<'m>,
        when_false: Value<'m>,
    },
}

impl<'m> Step<'m> {
    fn read(operation: Operation<'m>) -> Option<Self> {
        match (OpKind::read(operation)?, operation.operands().as_slice()) {
            (OpKind::ArrayInject, &[state, address, data]) => Some(Self::Inject {
                state,
                address,
                data,
            }),
            (OpKind::Mux, &[condition, when_true, when_false]) => Some(Self::Select {
                condition,
                when_true,
                when_false,
            }),
            _ => None,
        }
    }

    fn states(self) -> impl Iterator<Item = Value<'m>> {
        match self {
            Self::Inject { state, .. } => [Some(state), None],
            Self::Select {
                when_true,
                when_false,
                ..
            } => [Some(when_true), Some(when_false)],
        }
        .into_iter()
        .flatten()
    }
}

struct Node<'m> {
    operation: Operation<'m>,
    step: Step<'m>,
    immediate_dominator: Position,
}

struct WriteTree<'m> {
    nodes: Vec<Node<'m>>,
    positions: HashMap<Value<'m>, Position>,
}

impl<'m> WriteTree<'m> {
    fn read(register: Operation<'m>, next: Value<'m>) -> Option<Self> {
        let mut tree = Self {
            nodes: Vec::new(),
            positions: HashMap::from([(register.results()[0], REGISTER)]),
        };
        let mut opened = HashSet::new();
        let mut pending = vec![next];
        while let Some(&value) = pending.last() {
            if tree.positions.contains_key(&value) {
                pending.pop();
                continue;
            }
            let operation = value.defining_operation(register.api)?;
            let step = Step::read(operation)?;
            let unplaced: Vec<_> = step
                .states()
                .filter(|state| !tree.positions.contains_key(state))
                .collect();
            if unplaced.is_empty() {
                tree.place(value, operation, step);
            } else if opened.insert(value) {
                pending.extend(unplaced);
            } else {
                return None;
            }
        }
        Some(tree)
    }

    fn place(&mut self, value: Value<'m>, operation: Operation<'m>, step: Step<'m>) {
        let immediate_dominator = step
            .states()
            .map(|state| self.positions[&state])
            .reduce(|left, right| self.common_dominator(left, right))
            .expect("a step has a state");
        self.nodes.push(Node {
            operation,
            step,
            immediate_dominator,
        });
        self.positions.insert(value, self.nodes.len());
    }

    fn node(&self, position: Position) -> &Node<'m> {
        &self.nodes[position - 1]
    }

    fn common_dominator(&self, mut left: Position, mut right: Position) -> Position {
        while left != right {
            let later = if left > right { &mut left } else { &mut right };
            *later = self.node(*later).immediate_dominator;
        }
        left
    }

    fn contains(&self, operation: Operation<'m>) -> bool {
        operation
            .results()
            .first()
            .is_some_and(|result| self.positions.contains_key(result))
    }

    fn is_private(&self) -> bool {
        self.nodes.iter().all(|node| {
            node.operation.results()[0]
                .users(node.operation.api)
                .all(|user| self.contains(user))
        })
    }

    fn writes(&self) -> Option<Vec<Write<'m>>> {
        let mut expansions_left = MAX_EXPANSIONS_PER_NODE * self.nodes.len();
        let mut last_first = Vec::new();
        let mut pending = vec![(self.nodes.len(), REGISTER, Vec::new())];
        while let Some((from, until, guard)) = pending.pop() {
            if from == until {
                continue;
            }
            expansions_left = expansions_left.checked_sub(1)?;
            let node = self.node(from);
            pending.push((node.immediate_dominator, until, guard.clone()));
            match node.step {
                Step::Inject { address, data, .. } => last_first.push(Write {
                    guard: without_implied(node.operation.api, guard),
                    address,
                    data,
                    origin: node.operation,
                }),
                Step::Select {
                    condition: value,
                    when_true,
                    when_false,
                } => {
                    for (state, polarity) in [(when_true, true), (when_false, false)] {
                        let mut guard = guard.clone();
                        guard.push(Literal { value, polarity });
                        pending.push((self.positions[&state], node.immediate_dominator, guard));
                    }
                }
            }
        }
        last_first.reverse();
        Some(last_first)
    }
}

fn without_implied<'m>(api: &'static Api, mut guard: Vec<Literal<'m>>) -> Vec<Literal<'m>> {
    let mut kept = HashSet::new();
    guard.retain(|literal| kept.insert(*literal));
    guard.retain(|literal| {
        let implied = literal.polarity
            && alternatives(api, literal.value).into_iter().any(|value| {
                let polarity = true;
                value != literal.value && kept.contains(&Literal { value, polarity })
            });
        if implied {
            kept.remove(literal);
        }
        !implied
    });
    guard
}

fn alternatives<'m>(api: &'static Api, value: Value<'m>) -> Vec<Value<'m>> {
    value
        .defining_operation(api)
        .filter(|operation| OpKind::read(*operation) == Some(OpKind::Or))
        .map_or(Vec::new(), Operation::operands)
}

impl<'m> Ram<'m> {
    fn read(register: Operation<'m>) -> Option<Self> {
        let Some(OpKind::Register(Register {
            name,
            next,
            clock,
            enable: None,
            reset: None,
            preset: None,
        })) = OpKind::read(register)
        else {
            return None;
        };
        let state = register.results()[0];
        let Some(Type::Array { length, element }) = Type::of(register.api, state) else {
            return None;
        };
        let Type::Integer { width } = *element else {
            return None;
        };
        if length < 2 || width < 1 {
            return None;
        }
        let tree = WriteTree::read(register, next)?;
        let reads: Vec<_> = state
            .users(register.api)
            .filter(|user| !tree.contains(*user))
            .collect();
        let only_reads = reads
            .iter()
            .all(|user| OpKind::read(*user) == Some(OpKind::ArrayGet));
        if reads.is_empty() || !only_reads || !tree.is_private() {
            return None;
        }
        let writes = tree.writes()?;
        (!writes.is_empty()).then_some(Self {
            register,
            clock,
            memory: Memory {
                name,
                depth: length,
                width,
                mask_width: None,
                read_latency: 0,
                write_latency: 1,
                read_under_write: ReadUnderWrite::Old,
                write_under_write: WriteUnderWrite::PortOrder,
            },
            reads,
            writes,
            tree,
        })
    }

    fn rewrite(self, rewriter: &mut Rewriter<'m>) {
        let Self {
            register, clock, ..
        } = self;
        rewriter.insert_before(register, register);
        let memory = rewriter.memory(&self.memory);
        for write in self.writes {
            rewriter.insert_before(register, write.origin);
            let enable = enable(rewriter, &write.guard);
            rewriter.memory_write(MemoryWrite {
                memory,
                address: write.address,
                clock,
                enable,
                data: write.data,
                mask: None,
            });
        }
        for read in self.reads {
            rewriter.insert_before(read, read);
            let port = MemoryRead {
                memory,
                address: read.operands()[1],
                clock,
                enable: None,
            };
            let ty = read.results()[0].raw_type(read.api);
            let data = rewriter.memory_read(port, ty);
            unsafe { rewriter.replace(read, data) };
        }
        register.drop_operands();
        for node in self.tree.nodes.into_iter().rev() {
            unsafe { rewriter.erase(node.operation) };
        }
        unsafe { rewriter.erase(register) };
    }
}

fn enable<'m>(rewriter: &Rewriter<'m>, guard: &[Literal<'m>]) -> Option<Value<'m>> {
    let conditions: Vec<_> = guard
        .iter()
        .map(|literal| match literal.polarity {
            true => literal.value,
            false => rewriter.not(literal.value),
        })
        .collect();
    match conditions.as_slice() {
        [] => None,
        [condition] => Some(*condition),
        conditions => Some(rewriter.and(conditions)),
    }
}
