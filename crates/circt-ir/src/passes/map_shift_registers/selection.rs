use std::collections::{HashMap, HashSet};

use super::super::pins::{Data, Literal, Reader};
use super::chains::{through_mux, Stages};
use crate::ffi::MlirOperation;
use crate::operation::Operation;
use crate::view::{OpKind, Type};
use crate::wiring::Bit;

/// A place where an op reads a bit, as a key.
type Place = (MlirOperation, usize, u32);

fn key(place: Reader<'_>) -> Place {
    (place.operation.raw, place.operand, place.index)
}

/// The choice of one stage from the end of a row.
pub(super) struct Selection<'m> {
    /// The bit that shows the chosen stage.
    pub(super) root: Bit<'m>,
    /// The first stage that it can choose. The last one ends the row.
    pub(super) first: usize,
    /// The number of the chosen stage, counted from `first`, with the least significant
    /// bit first.
    pub(super) tap: Vec<Data<'m>>,
}

/// The muxes and the arrays below one bit, which all end at stages of one row.
struct Tree<'m> {
    choice: Choice<'m>,
    leaves: HashSet<usize>,
    places: HashSet<Place>,
    selects: HashSet<Bit<'m>>,
}

enum Choice<'m> {
    Stage(usize),
    Mux {
        select: Literal<'m>,
        high: Box<Choice<'m>>,
        low: Box<Choice<'m>>,
    },
}

impl<'m> Choice<'m> {
    /// Bit `bit` of the number of the chosen stage.
    fn number(&self, first: usize, bit: u32) -> Data<'m> {
        match self {
            Self::Stage(stage) => Data::Bit(Bit::Constant((stage - first) >> bit & 1 == 1)),
            Self::Mux { select, high, low } => {
                let [high, low] = [high, low].map(|arm| arm.number(first, bit));
                match (&high, &low) {
                    _ if high == low => high,
                    (Data::Bit(Bit::Constant(level)), Data::Bit(Bit::Constant(_)))
                        if *level == select.active =>
                    {
                        Data::Bit(select.bit)
                    }
                    _ => Data::Mux {
                        select: *select,
                        high: Box::new(high),
                        low: Box::new(low),
                    },
                }
            }
        }
    }
}

/// Finds what chooses among the stages of a row.
pub(super) struct Selector<'a, 'm> {
    stages: &'a Stages<'m>,
    row: &'a [Bit<'m>],
    positions: HashMap<Bit<'m>, usize>,
}

impl<'a, 'm> Selector<'a, 'm> {
    pub(super) fn new(stages: &'a Stages<'m>, row: &'a [Bit<'m>]) -> Self {
        Self {
            stages,
            row,
            positions: row.iter().copied().zip(0..).collect(),
        }
    }

    /// The selection that is the only other reader of the stages from `first` to the
    /// end of the row. It has as many select bits as the number of a stage.
    pub(super) fn from(&self, first: usize) -> Option<Selection<'m>> {
        let last = self.row.len() - 1;
        let place = self.stages.uses(self.row[first]).others.first()?;
        let mut root = self.output(*place)?;
        let mut tree = self.tree(root)?;
        while let Some(above) = self.above(root) {
            let Some(larger) = self.tree(above) else {
                break;
            };
            (root, tree) = (above, larger);
        }
        let is_read_alone = |stage: &usize| {
            let others = &self.stages.uses(self.row[*stage]).others;
            others
                .iter()
                .all(|place| tree.places.contains(&key(*place)))
        };
        let width = (last - first).checked_ilog2()? + 1;
        let fits = tree.leaves.iter().min() == Some(&first)
            && tree.leaves.contains(&last)
            && (first..=last).all(|stage| is_read_alone(&stage))
            && self.stages.ends_a_row(self.row[last])
            && tree.selects.len() == width as usize;
        fits.then(|| Selection {
            root,
            first,
            tap: (0..width)
                .map(|bit| tree.choice.number(first, bit))
                .collect(),
        })
    }

    /// The bit of a mux or of an element of an array that shows what is at `place`.
    fn output(&self, place: Reader<'m>) -> Option<Bit<'m>> {
        let api = self.stages.api;
        match OpKind::read(place.operation)? {
            OpKind::Mux => through_mux(place),
            OpKind::ArrayCreate => {
                let array = place.operation.results()[0];
                let mut users = array.users(api);
                let get = users.next().filter(|_| users.next().is_none())?;
                (OpKind::read(get)? == OpKind::ArrayGet).then(|| Bit::Signal {
                    value: get.results()[0],
                    index: place.index,
                })
            }
            OpKind::ArrayGet if place.operand == 0 => {
                let value = place.operation.results()[0];
                let index = place.index % Type::of(api, value)?.width() as u32;
                Some(Bit::Signal { value, index })
            }
            _ => None,
        }
    }

    /// The mux output that shows `bit`, if nothing else reads it.
    fn above(&self, bit: Bit<'m>) -> Option<Bit<'m>> {
        match self.stages.readers.of_bit(bit) {
            [place] => through_mux(*place),
            _ => None,
        }
    }

    fn tree(&self, root: Bit<'m>) -> Option<Tree<'m>> {
        let mut tree = Tree {
            choice: Choice::Stage(0),
            leaves: HashSet::new(),
            places: HashSet::new(),
            selects: HashSet::new(),
        };
        tree.choice = self.choice(root, &mut tree)?;
        Some(tree)
    }

    fn choice(&self, root: Bit<'m>, tree: &mut Tree<'m>) -> Option<Choice<'m>> {
        let api = self.stages.api;
        let Bit::Signal { value, index } = root else {
            return None;
        };
        let operation = value.defining_operation(api)?;
        let operands = operation.operands();
        match OpKind::read(operation)? {
            OpKind::Mux => {
                let select = Literal::of(api, Bit::of(api, operands[0], 0), true);
                tree.selects.insert(select.bit);
                let mut arm = |operand: usize| {
                    let place = Reader {
                        operation,
                        operand,
                        index,
                    };
                    let bit = Bit::of(api, operands[operand], index);
                    let is_alone = self.stages.readers.of_bit(bit).len() == 1;
                    match self.positions.contains_key(&bit) {
                        true => self.stage(bit, place, tree),
                        false if is_alone => self.choice(bit, tree),
                        false => None,
                    }
                };
                Some(Choice::Mux {
                    select,
                    high: Box::new(arm(1)?),
                    low: Box::new(arm(2)?),
                })
            }
            OpKind::ArrayGet => {
                let elements = self.elements(operation, index)?.into_iter();
                let elements = elements.map(|(bit, place)| self.stage(bit, place, tree));
                let elements = elements.collect::<Option<Vec<_>>>()?;
                let selects = Bit::all(api, operands[1]);
                let selects: Vec<_> = selects.map(|bit| Literal::of(api, bit, true)).collect();
                tree.selects.extend(selects.iter().map(|select| select.bit));
                nested(elements, &selects)
            }
            _ => None,
        }
    }

    /// Bit `lane` of each element that an op chooses from, with the place that reads it.
    fn elements(&self, get: Operation<'m>, lane: u32) -> Option<Vec<(Bit<'m>, Reader<'m>)>> {
        let api = self.stages.api;
        let array = get.operands()[0];
        let Some(Type::Array { length, element }) = Type::of(api, array) else {
            return None;
        };
        let made = array.defining_operation(api);
        let made = made.filter(|made| OpKind::read(*made) == Some(OpKind::ArrayCreate));
        let elements = (0..length as u32).map(|number| match made {
            Some(operation) => {
                let operand = (length as u32 - 1 - number) as usize;
                let place = Reader {
                    operation,
                    operand,
                    index: lane,
                };
                (Bit::of(api, operation.operands()[operand], lane), place)
            }
            None => {
                let index = number * element.width() as u32 + lane;
                let place = Reader {
                    operation: get,
                    operand: 0,
                    index,
                };
                (Bit::of(api, array, index), place)
            }
        });
        Some(elements.collect())
    }

    fn stage(&self, bit: Bit<'m>, place: Reader<'m>, tree: &mut Tree<'m>) -> Option<Choice<'m>> {
        let stage = *self.positions.get(&bit)?;
        tree.leaves.insert(stage);
        tree.places.insert(key(place));
        Some(Choice::Stage(stage))
    }
}

/// The choice of an element by its number, with the least significant bit first. A
/// number without an element chooses any of them.
fn nested<'m>(mut elements: Vec<Choice<'m>>, selects: &[Literal<'m>]) -> Option<Choice<'m>> {
    let Some((select, rest)) = selects.split_last() else {
        return elements.pop();
    };
    let half = 1 << rest.len();
    if elements.len() <= half {
        return nested(elements, rest);
    }
    let high = elements.split_off(half);
    Some(Choice::Mux {
        select: *select,
        high: Box::new(nested(high, rest)?),
        low: Box::new(nested(elements, rest)?),
    })
}
