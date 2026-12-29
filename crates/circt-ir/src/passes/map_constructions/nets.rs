use std::collections::HashMap;

use crate::ffi::Api;
use crate::logic::{Literal, Network, NodeId};
use crate::operation::Value;
use crate::target::Picoseconds;
use crate::view::OpKind;
use crate::wiring::Bit;

/// Beyond this many ops in a row, a bit counts as unlike all others.
const DEPTH: usize = 200;

/// A net by its number, or its complement if the lowest bit is set. Number 0 is constant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) struct Net(u32);

impl Net {
    pub(super) fn numbered(number: usize) -> Self {
        Self((number as u32) << 1)
    }

    pub(super) fn constant(value: bool) -> Self {
        Self(0).inverted_if(value)
    }

    pub(super) fn number(self) -> usize {
        (self.0 >> 1) as usize
    }

    pub(super) fn is_constant(self) -> bool {
        self.number() == 0
    }

    pub(super) fn is_inverted(self) -> bool {
        self.0 & 1 == 1
    }

    pub(super) fn inverted_if(self, inverted: bool) -> Self {
        Self(self.0 ^ u32::from(inverted))
    }

    /// How the parameters of a map file name the net.
    pub(super) fn code(self) -> u32 {
        self.0
    }
}

/// Finds the bits of a module that are always equal or opposite, because they are the same
/// logic of the same bits.
pub(super) struct Nets<'m> {
    api: &'static Api,
    network: Network,
    known: HashMap<Bit<'m>, Literal>,
    /// The first bit for each node, and whether it is the complement.
    bits: HashMap<NodeId, (Bit<'m>, bool)>,
}

impl<'m> Nets<'m> {
    pub(super) fn new(api: &'static Api) -> Self {
        Self {
            api,
            network: Network::new(Picoseconds(0)),
            known: HashMap::new(),
            bits: HashMap::new(),
        }
    }

    pub(super) fn api(&self) -> &'static Api {
        self.api
    }

    pub(super) fn all(&mut self, value: Value<'m>) -> Vec<Net> {
        let bits = Bit::all(self.api, value);
        bits.map(|bit| self.net(bit)).collect()
    }

    pub(super) fn net(&mut self, bit: Bit<'m>) -> Net {
        let literal = self.literal(bit, DEPTH);
        let node = literal.node();
        let is_inverted = match self.bits.get(&node) {
            Some((_, is_complement)) => literal.is_inverted() != *is_complement,
            None => literal.is_inverted(),
        };
        Net::numbered(node.index()).inverted_if(is_inverted)
    }

    /// The bit with a number that [`Self::net`] gave.
    pub(super) fn bit(&self, number: usize) -> Bit<'m> {
        let (bit, _) = self.bits[&NodeId::at(number)];
        bit
    }

    fn literal(&mut self, bit: Bit<'m>, depth: usize) -> Literal {
        let (value, index) = match bit {
            Bit::Constant(constant) => return Literal::constant(constant),
            Bit::Signal { value, index } => (value, index),
        };
        if let Some(literal) = self.known.get(&bit) {
            return *literal;
        }
        let logic = depth.checked_sub(1);
        let logic = logic.and_then(|depth| self.logic(value, index, depth));
        let literal = logic.unwrap_or_else(|| self.network.leaf(Picoseconds(0), []));
        self.known.insert(bit, literal);
        if literal.node() != Literal::FALSE.node() {
            let first = self.bits.entry(literal.node());
            first.or_insert_with(|| (bit, literal.is_inverted()));
        }
        literal
    }

    /// Returns `None` for a bit that is not the logic of other bits.
    fn logic(&mut self, value: Value<'m>, index: u32, depth: usize) -> Option<Literal> {
        let operation = value.defining_operation(self.api)?;
        let operands = operation.operands();
        let mut input =
            |operand: Value<'m>, index: u32| self.literal(Bit::of(self.api, operand, index), depth);
        let kind = OpKind::read(operation)?;
        if kind == OpKind::Mux {
            let choice = input(operands[0], 0);
            let [high, low] = [operands[1], operands[2]].map(|operand| input(operand, index));
            let high = self.network.and(choice, high);
            let low = self.network.and(!choice, low);
            return Some(self.network.or(high, low));
        }
        let gate = match kind {
            OpKind::And => Network::and,
            OpKind::Or => Network::or,
            OpKind::Xor => Network::xor,
            _ => return None,
        };
        let inputs: Vec<_> = operands.iter().map(|value| input(*value, index)).collect();
        let inputs = inputs.into_iter();
        inputs.reduce(|one, other| gate(&mut self.network, one, other))
    }
}
