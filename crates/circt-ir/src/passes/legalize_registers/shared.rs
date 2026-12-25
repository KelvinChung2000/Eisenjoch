use std::collections::HashMap;

use super::{StoragePins, StorageWord};
use crate::description::Trigger;
use crate::passes::pins::{Clause, Condition, Data, Literal};
use crate::wiring::Bit;

/// The bits that need no cell of their own.
pub(super) struct Shared<'m> {
    /// An earlier bit with the same value, or a constant.
    sources: HashMap<Bit<'m>, Bit<'m>>,
}

impl<'m> Shared<'m> {
    /// Looks for constant bits and for bits with equal pins until it finds no more, and
    /// makes the pins refer to the bits that keep a cell.
    pub(super) fn among(words: &mut [StorageWord<'m>]) -> Self {
        let mut shared = Self {
            sources: HashMap::new(),
        };
        loop {
            let known = shared.sources.len();
            let mut originals: HashMap<StoragePins<'m>, Bit<'m>> = HashMap::new();
            for storage in words.iter_mut().flat_map(|word| &mut word.bits) {
                if shared.sources.contains_key(&storage.held) {
                    continue;
                }
                shared.resolve(&mut storage.pins);
                let source = match storage.pins.constant() {
                    Some(constant) => Bit::Constant(constant),
                    None => *originals
                        .entry(storage.pins.clone())
                        .or_insert(storage.held),
                };
                if source != storage.held {
                    shared.sources.insert(storage.held, source);
                }
            }
            if shared.sources.len() == known {
                return shared;
            }
        }
    }

    /// The bit or the constant that has the value of `bit`.
    pub(super) fn source(&self, mut bit: Bit<'m>) -> Bit<'m> {
        while let Some(source) = self.sources.get(&bit) {
            bit = *source;
        }
        bit
    }

    fn resolve(&self, pins: &mut StoragePins<'m>) {
        self.resolve_clauses(&mut pins.enable);
        if let Some((_, condition)) = &mut pins.reset {
            self.resolve_condition(condition);
        }
        self.resolve_literal(&mut pins.clock);
        self.resolve_data(&mut pins.data);
    }

    fn resolve_condition(&self, condition: &mut Condition<'m>) {
        for product in condition {
            self.resolve_clauses(product);
        }
    }

    fn resolve_clauses(&self, clauses: &mut [Clause<'m>]) {
        for Clause(literals) in clauses {
            for literal in literals {
                self.resolve_literal(literal);
            }
        }
    }

    fn resolve_literal(&self, literal: &mut Literal<'m>) {
        literal.bit = self.source(literal.bit);
    }

    fn resolve_data(&self, data: &mut Data<'m>) {
        match data {
            Data::Bit(bit) => *bit = self.source(*bit),
            Data::Mux { select, high, low } => {
                self.resolve_literal(select);
                self.resolve_data(high);
                self.resolve_data(low);
            }
        }
    }
}

impl StoragePins<'_> {
    /// The value of a flip-flop that can start with, load and reset to one value only.
    fn constant(&self) -> Option<bool> {
        let never_loads = self.enable.iter().any(|Clause(literals)| {
            let mut literals = literals.iter();
            literals.all(|literal| literal.bit == Bit::Constant(!literal.active))
        });
        let loaded = match (never_loads, &self.data) {
            (true, _) => None,
            (false, Data::Bit(Bit::Constant(value))) => Some(*value),
            (false, _) => return None,
        };
        if self.trigger == Trigger::Level {
            return None;
        }
        let reset = self.reset.as_ref().map(|(value, _)| *value);
        let mut values = [self.start, loaded, reset].into_iter().flatten();
        let value = values.next().unwrap_or_default();
        values.all(|other| other == value).then_some(value)
    }
}
