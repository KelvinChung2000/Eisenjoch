use std::collections::{HashMap, HashSet};

use super::super::pins::{Clause, Data, Literal, Muxes, Pins, Reader};
use crate::ffi::Api;
use crate::technology::shift_register::ShiftRegister;
use crate::view::{HwModule, OpKind, Register, Type};
use crate::wiring::Bit;

/// What makes a register bit load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Load<'m> {
    /// Holds after the active edge.
    pub(super) clock: Literal<'m>,
    /// The bit loads if all of the clauses hold.
    pub(super) enable: Vec<Clause<'m>>,
}

/// A register bit that a shift register could hold.
pub(super) struct Stage<'m> {
    pub(super) load: Load<'m>,
    pub(super) data: Data<'m>,
    /// The value before the first clock edge, if the source gives one.
    pub(super) start: Option<bool>,
}

impl<'m> Stage<'m> {
    /// `None` for a bit with a reset, for one that only ever loads one constant and for
    /// one that the shift registers of the technology cannot copy.
    fn of(
        api: &'static Api,
        muxes: &Muxes<'m>,
        library: &ShiftRegister,
        register: &Register<'m>,
        held: Bit<'m>,
        index: u32,
    ) -> Option<Self> {
        let literal = |signal| Literal::of(api, Bit::of(api, signal, 0), true);
        let start = register.preset.as_ref();
        let start = start.map(|preset| preset.value().bit(index.into()));
        if register.reset.is_some() || !library.can_start_with(start) {
            return None;
        }
        let mut pins = Pins {
            reset: None,
            enable: Vec::from_iter(register.enable.map(|enable| literal(enable).into())),
            data: Data::Bit(Bit::of(api, register.next, index)),
        };
        muxes.absorb(&mut pins, held, true);
        let is_constant = matches!(pins.data, Data::Bit(Bit::Constant(_)));
        let fits = pins.reset.is_none() && (pins.enable.is_empty() || library.has_enable);
        (fits && !is_constant).then(|| Self {
            load: Load {
                clock: literal(register.clock),
                enable: pins.enable,
            },
            data: pins.data,
            start,
        })
    }

    fn loads(&self, bit: Bit<'m>) -> bool {
        mentions(&self.data, bit)
    }
}

fn mentions<'m>(data: &Data<'m>, bit: Bit<'m>) -> bool {
    match data {
        Data::Bit(other) => *other == bit,
        Data::Mux { high, low, .. } => mentions(high, bit) || mentions(low, bit),
    }
}

/// The places that read the output of each register and of each mux.
pub(super) struct Readers<'m>(HashMap<Bit<'m>, Vec<Reader<'m>>>);

impl<'m> Readers<'m> {
    fn of(module: HwModule<'m>) -> Self {
        let api = module.operation().api;
        let mut readers: HashMap<Bit<'m>, Vec<Reader<'m>>> = HashMap::new();
        let is_followed = |operation| {
            matches!(
                OpKind::read(operation),
                Some(OpKind::Register(_) | OpKind::Mux)
            )
        };
        let body = module.operation().body();
        let followed: HashSet<_> = body
            .filter(|operation| is_followed(*operation))
            .flat_map(|operation| operation.results())
            .collect();
        for operation in module.operation().body() {
            if Bit::is_wiring(operation) {
                continue;
            }
            for (operand, value) in operation.operands().into_iter().enumerate() {
                if matches!(Type::of(api, value), Some(Type::Memory { .. })) {
                    continue;
                }
                for (index, bit) in (0..).zip(Bit::all(api, value)) {
                    if matches!(bit, Bit::Signal { value, .. } if followed.contains(&value)) {
                        readers.entry(bit).or_default().push(Reader {
                            operation,
                            operand,
                            index,
                        });
                    }
                }
            }
        }
        Self(readers)
    }

    pub(super) fn of_bit(&self, bit: Bit<'m>) -> &[Reader<'m>] {
        self.0.get(&bit).map_or(&[], Vec::as_slice)
    }
}

/// The output that shows the bit at a place, if the place is an arm of a mux.
pub(super) fn through_mux(place: Reader<'_>) -> Option<Bit<'_>> {
    let is_mux = OpKind::read(place.operation) == Some(OpKind::Mux);
    (is_mux && place.operand > 0).then(|| output(place))
}

fn output(place: Reader<'_>) -> Bit<'_> {
    Bit::Signal {
        value: place.operation.results()[0],
        index: place.index,
    }
}

/// Who reads the output of a stage. The muxes that hold it do not count.
#[derive(Default)]
pub(super) struct Uses<'m> {
    /// The stages that load the output at the same time as this stage loads.
    followers: Vec<Bit<'m>>,
    pub(super) others: Vec<Reader<'m>>,
}

/// The register bits of a module that a shift register could hold.
pub(super) struct Stages<'m> {
    pub(super) api: &'static Api,
    pub(super) readers: Readers<'m>,
    /// In the order of the module.
    order: Vec<Bit<'m>>,
    stages: HashMap<Bit<'m>, Stage<'m>>,
    uses: HashMap<Bit<'m>, Uses<'m>>,
}

impl<'m> Stages<'m> {
    pub(super) fn of(module: HwModule<'m>, muxes: &Muxes<'m>, library: &ShiftRegister) -> Self {
        let api = module.operation().api;
        let mut order = Vec::new();
        let mut stages = HashMap::new();
        for operation in module.operation().body() {
            let Some(OpKind::Register(register)) = OpKind::read(operation) else {
                continue;
            };
            let value = operation.results()[0];
            for index in 0..value.width(api) {
                let held = Bit::Signal { value, index };
                if let Some(stage) = Stage::of(api, muxes, library, &register, held, index) {
                    order.push(held);
                    stages.insert(held, stage);
                }
            }
        }
        let readers = Readers::of(module);
        let mut tracer = Tracer {
            readers: &readers,
            stages: &stages,
            dissolved: HashMap::new(),
        };
        let uses = order.iter().map(|bit| (*bit, tracer.uses(*bit)));
        let uses = uses.collect();
        Self {
            api,
            readers,
            order,
            stages,
            uses,
        }
    }

    pub(super) fn stage(&self, bit: Bit<'m>) -> &Stage<'m> {
        &self.stages[&bit]
    }

    pub(super) fn uses(&self, bit: Bit<'m>) -> &Uses<'m> {
        &self.uses[&bit]
    }

    /// The one stage that follows, whether something else reads the bit or not.
    pub(super) fn next(&self, bit: Bit<'m>) -> Option<Bit<'m>> {
        match self.uses(bit).followers[..] {
            [follower] => Some(follower),
            _ => None,
        }
    }

    /// Whether only the next stage reads the bit.
    pub(super) fn is_inside(&self, bit: Bit<'m>) -> bool {
        self.uses(bit).others.is_empty() && self.next(bit).is_some()
    }

    /// Whether no other stage loads the bit.
    pub(super) fn ends_a_row(&self, bit: Bit<'m>) -> bool {
        self.uses(bit).followers.is_empty()
    }

    /// All stages in rows that are as long as possible.
    pub(super) fn rows(&self) -> Vec<Vec<Bit<'m>>> {
        let previous = |bit: Bit<'m>| match self.stage(bit).data {
            Data::Bit(source) if self.stages.contains_key(&source) => {
                (self.next(source) == Some(bit)).then_some(source)
            }
            _ => None,
        };
        let mut rows = Vec::new();
        let mut visited = HashSet::new();
        for start in &self.order {
            if visited.contains(start) {
                continue;
            }
            let mut first = *start;
            while let Some(source) = previous(first).filter(|source| source != start) {
                first = source;
            }
            let mut row = Vec::new();
            let mut last = Some(first);
            while let Some(bit) = last.filter(|bit| visited.insert(*bit)) {
                row.push(bit);
                last = self.next(bit);
            }
            rows.push(row);
        }
        rows
    }
}

/// Follows the readers of a bit through the muxes that the pins of registers take in.
struct Tracer<'a, 'm> {
    readers: &'a Readers<'m>,
    stages: &'a HashMap<Bit<'m>, Stage<'m>>,
    /// The stages whose pins take in a mux, or `None` for a mux that remains.
    dissolved: HashMap<Bit<'m>, Option<Vec<Bit<'m>>>>,
}

impl<'m> Tracer<'_, 'm> {
    /// Whether a register reads the bit apart from what its pins do.
    fn loads(&self, register: Bit<'m>, bit: Bit<'m>) -> bool {
        let stage = self.stages.get(&register);
        stage.is_none_or(|stage| stage.loads(bit))
    }

    /// The registers that a place leads to, or `None` if something else reads it.
    fn registers(&mut self, place: Reader<'m>) -> Option<Vec<Bit<'m>>> {
        match OpKind::read(place.operation)? {
            OpKind::Register(_) if place.operand == 0 => Some(vec![output(place)]),
            _ => self.dissolved_into(through_mux(place)?),
        }
    }

    fn dissolved_into(&mut self, mux: Bit<'m>) -> Option<Vec<Bit<'m>>> {
        if let Some(known) = self.dissolved.get(&mux) {
            return known.clone();
        }
        let readers = self.readers;
        let registers = readers.of_bit(mux).iter().map(|place| {
            let registers = self.registers(*place)?;
            let remains = registers.iter().any(|register| self.loads(*register, mux));
            (!remains).then_some(registers)
        });
        let registers = registers.collect::<Option<Vec<_>>>();
        let registers = registers.map(|registers| registers.concat());
        self.dissolved.insert(mux, registers.clone());
        registers
    }

    fn uses(&mut self, bit: Bit<'m>) -> Uses<'m> {
        let mut uses = Uses::default();
        let readers = self.readers;
        for place in readers.of_bit(bit) {
            let Some(registers) = self.registers(*place) else {
                uses.others.push(*place);
                continue;
            };
            for register in registers {
                if !self.loads(register, bit) {
                    continue;
                }
                match self.follows(register, bit) {
                    true if uses.followers.contains(&register) => {}
                    true => uses.followers.push(register),
                    false => uses.others.push(*place),
                }
            }
        }
        uses
    }

    fn follows(&self, register: Bit<'m>, bit: Bit<'m>) -> bool {
        let stage = self.stages.get(&register);
        register != bit
            && stage.is_some_and(|stage| {
                stage.data == Data::Bit(bit) && stage.load == self.stages[&bit].load
            })
    }
}
