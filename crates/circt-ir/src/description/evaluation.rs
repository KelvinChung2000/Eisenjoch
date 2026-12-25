use std::collections::{BTreeSet, HashMap};

use super::options::{CellOption, OptionId, Relation};
use crate::ffi::Api;
use crate::operation::Value;
use crate::view::{OpKind, Predicate};
use crate::wiring::Bit;

/// The number of value combinations that one select may have.
const MAX_ROWS: usize = 1 << 12;

/// The options that a select has, which are too many to tabulate.
#[derive(Debug)]
pub(super) struct TooManyOptions;

/// The values of a select, each with the options that give it.
pub(super) type Table = Vec<(Vec<bool>, Relation)>;

/// The values of a description that depend on nothing but its options.
pub(super) struct Selects<'d, 'm> {
    pub(super) api: &'static Api,
    pub(super) options: &'d [CellOption],
    pub(super) ports: HashMap<Value<'m>, OptionId>,
    known: HashMap<Value<'m>, Option<BTreeSet<OptionId>>>,
}

impl<'d, 'm> Selects<'d, 'm> {
    pub(super) fn new(
        api: &'static Api,
        options: &'d [CellOption],
        ports: HashMap<Value<'m>, OptionId>,
    ) -> Self {
        Self {
            api,
            options,
            ports,
            known: HashMap::new(),
        }
    }

    /// The options that decide `value`, or `None` if something else does as well.
    pub(super) fn options_of(&mut self, value: Value<'m>) -> Option<BTreeSet<OptionId>> {
        if let Some(options) = self.known.get(&value) {
            return options.clone();
        }
        let options = self.find_options(value);
        self.known.insert(value, options.clone());
        options
    }

    fn find_options(&mut self, value: Value<'m>) -> Option<BTreeSet<OptionId>> {
        if let Some(option) = self.ports.get(&value) {
            return Some(BTreeSet::from([*option]));
        }
        let operation = value.defining_operation(self.api)?;
        let is_evaluated = matches!(
            OpKind::read(operation)?,
            OpKind::Constant(_)
                | OpKind::Extract { .. }
                | OpKind::Replicate
                | OpKind::Concat
                | OpKind::And
                | OpKind::Or
                | OpKind::Xor
                | OpKind::Mux
                | OpKind::ICmp(
                    Predicate::Eq
                        | Predicate::Ne
                        | Predicate::Ult
                        | Predicate::Ule
                        | Predicate::Ugt
                        | Predicate::Uge
                )
        );
        if !is_evaluated {
            return None;
        }
        let mut options = BTreeSet::new();
        for operand in operation.operands() {
            options.extend(self.options_of(operand)?);
        }
        Some(options)
    }

    /// For each value that `value` can have, the options that give it.
    pub(super) fn tabulate(
        &self,
        options: &BTreeSet<OptionId>,
        value: Value<'m>,
    ) -> Result<Table, TooManyOptions> {
        let mut rows = vec![Vec::new()];
        for option in options {
            let values = self.options[option.0].values();
            let longer = rows.iter().flat_map(|row| {
                values
                    .clone()
                    .map(move |value| [row.as_slice(), &[value]].concat())
            });
            rows = longer.collect();
            if rows.len() > MAX_ROWS {
                return Err(TooManyOptions);
            }
        }
        let options: Vec<_> = options.iter().copied().collect();
        let mut groups: Vec<(Vec<bool>, Vec<Vec<u8>>)> = Vec::new();
        for row in rows {
            let settings: HashMap<_, _> = options.iter().copied().zip(row.clone()).collect();
            let bits = Bit::all(self.api, value).map(|bit| self.evaluate(&settings, bit));
            let bits: Vec<_> = bits.collect();
            match groups.iter_mut().find(|(known, _)| *known == bits) {
                Some((_, rows)) => rows.push(row),
                None => groups.push((bits, vec![row])),
            }
        }
        let relation = |rows| Relation::new(options.clone(), rows);
        let groups = groups.into_iter();
        Ok(groups.map(|(bits, rows)| (bits, relation(rows))).collect())
    }

    /// The options that make bit `index` of `value` low, and those that make it high.
    pub(super) fn tabulate_bit(
        &self,
        options: &BTreeSet<OptionId>,
        value: Value<'m>,
        index: u32,
    ) -> Result<[Relation; 2], TooManyOptions> {
        let table = self.tabulate(options, value)?;
        let options: Vec<_> = options.iter().copied().collect();
        Ok([false, true].map(|level| {
            let rows = table
                .iter()
                .filter(|(bits, _)| bits[index as usize] == level);
            let rows = rows.flat_map(|(_, relation)| relation.rows().iter().cloned());
            Relation::new(options.clone(), rows.collect())
        }))
    }

    fn evaluate(&self, settings: &HashMap<OptionId, u8>, bit: Bit<'m>) -> bool {
        let (value, index) = match bit {
            Bit::Constant(level) => return level,
            Bit::Signal { value, index } => (value, index),
        };
        if let Some(option) = self.ports.get(&value) {
            return settings[option] >> index & 1 == 1;
        }
        let operation = value.defining_operation(self.api);
        let operation = operation.expect("only the options are ports of a select");
        let operands = operation.operands();
        let bit = |operand, index| self.evaluate(settings, Bit::of(self.api, operand, index));
        match OpKind::read(operation) {
            Some(OpKind::And) => operands.iter().all(|operand| bit(*operand, index)),
            Some(OpKind::Or) => operands.iter().any(|operand| bit(*operand, index)),
            Some(OpKind::Xor) => {
                let ones = operands.iter().filter(|operand| bit(**operand, index));
                ones.count() % 2 == 1
            }
            Some(OpKind::Mux) => match bit(operands[0], 0) {
                true => bit(operands[1], index),
                false => bit(operands[2], index),
            },
            Some(OpKind::ICmp(predicate)) => {
                let [left, right] = [operands[0], operands[1]].map(|operand| {
                    let bits = Bit::all(self.api, operand);
                    let bits = bits.map(|bit| self.evaluate(settings, bit));
                    let mut bits: Vec<_> = bits.collect();
                    bits.reverse();
                    bits
                });
                match predicate {
                    Predicate::Eq => left == right,
                    Predicate::Ne => left != right,
                    Predicate::Ult => left < right,
                    Predicate::Ule => left <= right,
                    Predicate::Ugt => left > right,
                    Predicate::Uge => left >= right,
                    _ => unreachable!("a select has no other comparison"),
                }
            }
            _ => unreachable!("a select has no other operator"),
        }
    }
}
