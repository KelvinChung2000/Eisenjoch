use std::collections::{HashMap, HashSet};

use num_bigint::BigUint;

use super::reader::{Bit, Logic, Reader};
use crate::logic::{Cover, Driver, Signal};
use crate::operation::{Operation, Value};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::view::HwModule;

/// Makes the LUTs of `cover`, gives them to the ops that read the logic, and erases
/// the logic.
pub(super) fn write<'m>(module: HwModule<'m>, logic: &Logic<'m>, cover: &Cover) {
    let end = module.operation().block_terminator();
    rewrite_module(module, |rewriter| {
        let mut wiring = Wiring::default();
        for lut in &cover.luts {
            let origin = logic.origin(lut.origin).unwrap_or(end);
            rewriter.insert_before(origin, origin);
            let inputs = lut.inputs.iter().rev();
            let inputs = inputs.map(|input| {
                let bit = wiring.bit(logic, *input);
                wiring.single(rewriter, bit)
            });
            let inputs: Vec<_> = inputs.collect();
            let outputs = (0..1 << inputs.len()).map(|index| lut.table.output(index));
            let value = rewriter.truth_table(&inputs, &outputs.collect::<Vec<_>>());
            wiring.luts.push(value);
        }
        let mut drivers = cover.roots.iter();
        for Reader { operation, operand } in &logic.readers {
            let old = operation.operands()[*operand];
            let width = old.width(operation.api) as usize;
            let bits = drivers.by_ref().take(width).map(|driver| match driver {
                Driver::Constant(value) => Source::Constant(*value),
                Driver::Signal(signal) => Source::Signal(wiring.bit(logic, *signal)),
            });
            let bits: Vec<_> = bits.collect();
            rewriter.insert_before(*operation, *operation);
            let new = wiring.word(rewriter, bits);
            operation.set_operand(*operand, new);
        }
        erase_unread(rewriter, &logic.replaced);
    });
}

fn erase_unread<'m>(rewriter: &mut Rewriter<'m>, operations: &[Operation<'m>]) {
    let mut left: HashSet<_> = operations.iter().map(|operation| operation.raw).collect();
    let mut pending = operations.to_vec();
    while let Some(operation) = pending.pop() {
        let is_read = || {
            let results = operation.results().into_iter();
            let mut users = results.flat_map(|result| result.users(operation.api));
            users.next().is_some()
        };
        if !left.contains(&operation.raw) || is_read() {
            continue;
        }
        let operands = operation.operands().into_iter();
        pending.extend(operands.filter_map(|operand| operand.defining_operation(operation.api)));
        left.remove(&operation.raw);
        unsafe { rewriter.erase(operation) };
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Source<'m> {
    Constant(bool),
    Signal(Bit<'m>),
}

/// The wires between the ops that the pass makes, each of them once.
#[derive(Default)]
struct Wiring<'m> {
    luts: Vec<Value<'m>>,
    singles: HashMap<Bit<'m>, Value<'m>>,
    words: HashMap<Vec<Source<'m>>, Value<'m>>,
}

impl<'m> Wiring<'m> {
    fn bit(&self, logic: &Logic<'m>, signal: Signal) -> Bit<'m> {
        match signal {
            Signal::Leaf(leaf) => logic.leaf(leaf),
            Signal::Lut(id) => Bit {
                value: self.luts[id.index()],
                index: 0,
            },
        }
    }

    fn single(&mut self, rewriter: &Rewriter<'m>, bit: Bit<'m>) -> Value<'m> {
        let extract = || part(rewriter, bit, 1);
        *self.singles.entry(bit).or_insert_with(extract)
    }

    /// The bits as one value, the lowest one first.
    fn word(&mut self, rewriter: &Rewriter<'m>, bits: Vec<Source<'m>>) -> Value<'m> {
        if let Some(word) = self.words.get(&bits) {
            return *word;
        }
        let mut parts = Vec::new();
        let mut rest = bits.as_slice();
        while let Some(first) = rest.first() {
            let run = rest.iter().zip(0..);
            let run = run.take_while(|(source, offset)| first.is_followed_by(**source, *offset));
            let (part, others) = rest.split_at(run.count());
            rest = others;
            parts.push(match *first {
                Source::Constant(_) => constant(rewriter, part),
                Source::Signal(bit) if part.len() == 1 => self.single(rewriter, bit),
                Source::Signal(bit) => self::part(rewriter, bit, part.len() as u32),
            });
        }
        parts.reverse();
        let word = match parts[..] {
            [whole] => whole,
            _ => rewriter.concat(&parts),
        };
        self.words.insert(bits, word);
        word
    }
}

impl Source<'_> {
    /// Whether one constant or one extract can give both, `offset` bits apart.
    fn is_followed_by(self, other: Self, offset: u32) -> bool {
        match (self, other) {
            (Self::Constant(_), Self::Constant(_)) => true,
            (Self::Signal(first), Self::Signal(other)) => {
                first.value == other.value && first.index + offset == other.index
            }
            _ => false,
        }
    }
}

/// The `width` bits of a value from `lowest` on.
fn part<'m>(rewriter: &Rewriter<'m>, lowest: Bit<'m>, width: u32) -> Value<'m> {
    let Bit { value, index } = lowest;
    match value.width(rewriter.api()) == width {
        true => value,
        false => rewriter.extract(value, index, width),
    }
}

fn constant<'m>(rewriter: &Rewriter<'m>, bits: &[Source<'m>]) -> Value<'m> {
    let mut value = BigUint::ZERO;
    for (bit, index) in bits.iter().zip(0..) {
        value.set_bit(index, *bit == Source::Constant(true));
    }
    rewriter.constant(bits.len() as u32, &value)
}
