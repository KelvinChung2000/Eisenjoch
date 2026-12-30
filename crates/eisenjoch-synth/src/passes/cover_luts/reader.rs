use std::collections::HashMap;

use num_bigint::BigUint;

use crate::ffi::{Api, MlirOperation};
use crate::known_bits::constant;
use crate::logic::{LeafId, Literal, Network, Origin, Path};
use crate::operation::{Operation, Value};
use crate::pass::PassFailure;
use crate::target::{Delay, LutLibrary, OperandLimit, Picoseconds};
use crate::timing::{Boundaries, CellBit, Port, Settling};
use crate::view::{HwModule, OpKind, Predicate, Type};

/// One bit of a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Bit<'m> {
    pub(super) value: Value<'m>,
    pub(super) index: u32,
}

/// An operand of an op that is not logic. Its bits are roots of the network.
pub(super) struct Reader<'m> {
    pub(super) operation: Operation<'m>,
    pub(super) operand: usize,
}

/// The logic of a module as a network, and where it touches the module.
pub(super) struct Logic<'m> {
    pub(super) network: Network,
    /// In the order of the roots.
    pub(super) readers: Vec<Reader<'m>>,
    /// The bits behind the leaves, or `None` for a leaf that only carries timing.
    leaves: Vec<Option<Bit<'m>>>,
    /// The op of each origin. An input port has none.
    operations: Vec<Option<Operation<'m>>>,
    /// The ops that the network replaces.
    pub(super) replaced: Vec<Operation<'m>>,
}

impl<'m> Logic<'m> {
    pub(super) fn read(
        module: HwModule<'m>,
        boundaries: &Boundaries<'_, 'm>,
        library: &LutLibrary,
    ) -> Result<Self, PassFailure> {
        let api = module.operation().api;
        let mut elaboration = Elaboration {
            api,
            boundaries,
            network: Network::new(gate_delay(library)),
            words: Vec::new(),
            ids: HashMap::new(),
            bits: Vec::new(),
            leaves: Vec::new(),
            fronts: Fronts::default(),
        };
        let mut readers = Vec::new();
        let mut replaced = Vec::new();
        for operation in module.operation().body() {
            if Function::of(operation).is_some() {
                replaced.push(operation);
                continue;
            }
            let operands = operation.operands().into_iter().enumerate();
            for ((operand, value), port) in operands.zip(boundaries.ports(operation)?) {
                let Port { end, lut_inputs } = port;
                let Some(Type::Integer { width }) = Type::of(api, value) else {
                    continue;
                };
                let word = elaboration.word(value)?;
                for index in 0..width {
                    let source = elaboration.literal(Place { word, index })?;
                    let network = &mut elaboration.network;
                    let bit = Bit { value, index };
                    let fronts = &mut elaboration.fronts;
                    let literal = fronts.at_pin(network, operation, bit, source, lut_inputs);
                    elaboration.network.add_root(literal, end);
                }
                readers.push(Reader { operation, operand });
            }
        }
        Ok(Self {
            network: elaboration.network,
            readers,
            leaves: elaboration.leaves,
            operations: elaboration
                .words
                .iter()
                .map(|word| word.operation)
                .collect(),
            replaced,
        })
    }

    pub(super) fn leaf(&self, leaf: LeafId) -> Bit<'m> {
        self.leaves[leaf.index()].expect("logic reads no leaf that only carries timing")
    }

    pub(super) fn origin(&self, origin: Origin) -> Option<Operation<'m>> {
        self.operations[origin.0 as usize]
    }
}

/// The part of the delay of a LUT for each level of two-input gates in it.
fn gate_delay(library: &LutLibrary) -> Picoseconds {
    let levels = (library.max_inputs() as f64).log2();
    library.least_delay().scaled(1.0 / levels)
}

/// How the bits of a word follow from the bits of its operands.
pub(in crate::passes) enum Function {
    Constant(BigUint),
    And(Vec<bool>),
    Or,
    Xor,
    Mux,
    Parity,
    Table(Vec<bool>),
    Equality {
        inverted: bool,
    },
    Order {
        swapped: bool,
        inverted: bool,
        signed: bool,
    },
    Sum {
        subtracts: bool,
    },
    Extract {
        low_bit: u32,
    },
    Concat,
    Replicate,
    Reverse,
}

impl Function {
    /// Returns `None` for an op that is not logic.
    pub(in crate::passes) fn of(operation: Operation<'_>) -> Option<Self> {
        Some(match OpKind::read(operation)? {
            OpKind::Constant(constant) => Self::Constant(constant.value()),
            OpKind::And => Self::And(vec![false; operation.operands().len()]),
            OpKind::AndInverter(inverted) => Self::And(inverted),
            OpKind::Or => Self::Or,
            OpKind::Xor => Self::Xor,
            OpKind::Mux => {
                let ty = Type::of(operation.api, operation.results()[0]);
                matches!(ty, Some(Type::Integer { .. })).then_some(Self::Mux)?
            }
            OpKind::Parity => Self::Parity,
            OpKind::TruthTable(outputs) => Self::Table(outputs),
            OpKind::ICmp(predicate) => Self::comparison(operation, predicate)?,
            OpKind::Add if is_within(OperandLimit::SUM, operation) => {
                Self::Sum { subtracts: false }
            }
            OpKind::Sub if is_within(OperandLimit::SUM, operation) => Self::Sum { subtracts: true },
            OpKind::Extract { low_bit } => Self::Extract { low_bit },
            OpKind::Concat => Self::Concat,
            OpKind::Replicate => Self::Replicate,
            OpKind::Reverse => Self::Reverse,
            _ => return None,
        })
    }

    fn comparison(operation: Operation<'_>, predicate: Predicate) -> Option<Self> {
        let order = |swapped, inverted, signed| Self::Order {
            swapped,
            inverted,
            signed,
        };
        let function = match predicate {
            Predicate::Eq | Predicate::CaseEq => return Some(Self::Equality { inverted: false }),
            Predicate::Ne | Predicate::CaseNe => return Some(Self::Equality { inverted: true }),
            Predicate::Ult => order(false, false, false),
            Predicate::Ugt => order(true, false, false),
            Predicate::Uge => order(false, true, false),
            Predicate::Ule => order(true, true, false),
            Predicate::Slt => order(false, false, true),
            Predicate::Sgt => order(true, false, true),
            Predicate::Sge => order(false, true, true),
            Predicate::Sle => order(true, true, true),
            Predicate::WildcardEq | Predicate::WildcardNe => return None,
        };
        is_within(OperandLimit::COMPARISON, operation).then_some(function)
    }
}

/// Whether LUTs are the cheaper way to make a sum or a comparison.
pub(in crate::passes) fn is_within(limit: OperandLimit, operation: Operation<'_>) -> bool {
    let operands = operation.operands();
    let is_constant = |value: &Value<'_>| constant(operation.api, *value).is_some();
    let has_constant = operands.iter().any(is_constant);
    limit.admits(operands[0].width(operation.api), has_constant)
}

enum Rule<'m> {
    Logic(Function),
    Start(Picoseconds),
    /// Each bit settles after the bit below it.
    Carry(Delay),
    ByBit(Vec<CellBit<'m>>),
    /// Each bit depends on all bits of all operands. One further bit collects them.
    Block(Picoseconds),
}

struct Word<'m> {
    value: Value<'m>,
    operation: Option<Operation<'m>>,
    rule: Rule<'m>,
    operands: Vec<Value<'m>>,
    /// A value that is not an integer has one bit, which only carries its timing.
    width: u32,
    is_integer: bool,
    first_bit: usize,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WordId(usize);

#[derive(Clone, Copy)]
struct Place {
    word: WordId,
    index: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    New,
    Open,
    Done(Literal),
}

struct Elaboration<'b, 'c, 'm> {
    api: &'static Api,
    boundaries: &'b Boundaries<'c, 'm>,
    network: Network,
    words: Vec<Word<'m>>,
    ids: HashMap<Value<'m>, WordId>,
    bits: Vec<State>,
    leaves: Vec<Option<Bit<'m>>>,
    /// The LUTs in front of the pins of each op that take one.
    fronts: Fronts<'m>,
}

#[derive(Default)]
struct Fronts<'m>(HashMap<(MlirOperation, Bit<'m>), Literal>);

impl<'m> Fronts<'m> {
    /// The signal of a pin of `reader`, which comes from a LUT of its own if the pin takes one.
    fn at_pin(
        &mut self,
        network: &mut Network,
        reader: Operation<'m>,
        bit: Bit<'m>,
        source: Literal,
        lut_inputs: Option<usize>,
    ) -> Literal {
        lut_inputs.map_or(source, |max_inputs| {
            let front = self.0.entry((reader.raw, bit));
            *front.or_insert_with(|| network.front(source, max_inputs))
        })
    }
}

impl<'m> Elaboration<'_, '_, 'm> {
    fn word(&mut self, value: Value<'m>) -> Result<WordId, PassFailure> {
        if let Some(id) = self.ids.get(&value) {
            return Ok(*id);
        }
        let operation = value.defining_operation(self.api);
        let rule = match operation.and_then(Function::of) {
            Some(function) => Rule::Logic(function),
            None => match self.boundaries.settling(value)? {
                Settling::ByBit(bits) => Rule::ByBit(bits),
                Settling::AfterClock(time) => Rule::Start(time),
                Settling::AfterOperands(Delay {
                    lowest_bit,
                    carry: Picoseconds(0),
                }) => Rule::Block(lowest_bit),
                Settling::AfterOperands(delay) => Rule::Carry(delay),
            },
        };
        let (is_integer, width) = match Type::of(self.api, value) {
            Some(Type::Integer { width }) => (true, width),
            _ => (false, 1),
        };
        let first_bit = self.bits.len();
        let collector = usize::from(matches!(rule, Rule::Block(_)));
        self.bits
            .resize(first_bit + width as usize + collector, State::New);
        let id = WordId(self.words.len());
        self.words.push(Word {
            value,
            operation,
            rule,
            operands: operation.map_or_default(Operation::operands),
            width,
            is_integer,
            first_bit,
        });
        self.ids.insert(value, id);
        Ok(id)
    }

    fn state(&mut self, Place { word, index }: Place) -> &mut State {
        &mut self.bits[self.words[word.0].first_bit + index as usize]
    }

    fn is_logic(&self, place: Place) -> bool {
        matches!(self.words[place.word.0].rule, Rule::Logic(_))
    }

    /// The literal of a bit, after those of all bits that it depends on. A loop
    /// through an op that is not logic loses the timing of that op.
    fn literal(&mut self, place: Place) -> Result<Literal, PassFailure> {
        let mut stack = vec![place];
        while let Some(top) = stack.last().copied() {
            if let State::Done(_) = self.state(top) {
                stack.pop();
                continue;
            }
            *self.state(top) = State::Open;
            let inputs = self.inputs(top)?;
            let mut is_ready = true;
            let mut closes_loop = false;
            for input in &inputs {
                match self.state(*input) {
                    State::Done(_) => {}
                    State::New => {
                        stack.push(*input);
                        is_ready = false;
                    }
                    State::Open => closes_loop = true,
                }
            }
            if closes_loop {
                self.open_loop(&mut stack)?;
            } else if is_ready {
                let literals: Vec<_> = inputs.iter().map(|input| self.done(*input)).collect();
                self.finish(top, &literals);
                stack.pop();
            }
        }
        Ok(self.done(place))
    }

    fn done(&mut self, place: Place) -> Literal {
        match self.state(place) {
            State::Done(literal) => *literal,
            _ => unreachable!("the bit has a literal before its readers"),
        }
    }

    fn open_loop(&mut self, stack: &mut Vec<Place>) -> Result<(), PassFailure> {
        while let Some(place) = stack.pop() {
            if *self.state(place) != State::Open {
                continue;
            }
            if !self.is_logic(place) {
                self.finish(place, &[]);
                return Ok(());
            }
            *self.state(place) = State::New;
        }
        Err(PassFailure::CombinationalLoop)
    }

    fn finish(&mut self, place: Place, inputs: &[Literal]) {
        let Place { word: id, index } = place;
        let word = &self.words[id.0];
        let value = word.value;
        let is_signal = word.is_integer && index < word.width;
        self.network.set_origin(Origin(id.0 as u32));
        let path = |literal: &Literal, delay| Path {
            source: literal.node(),
            delay,
        };
        let literal = match &word.rule {
            Rule::Logic(function) => {
                let widths = word.operands.iter().map(|value| match function {
                    Function::Sum { .. } => index + 1,
                    _ => value.width(self.api),
                });
                let widths: Vec<_> = widths.collect();
                function.build(&mut self.network, index, &widths, inputs)
            }
            Rule::Start(time) => self.network.leaf(*time, []),
            Rule::ByBit(bits) => {
                let CellBit { start, paths } = bits[index as usize].clone();
                let reader = word.operation.expect("a cell gives each bit with paths");
                let paths = inputs.iter().zip(paths).map(|(input, cell)| {
                    let bit = Bit {
                        value: cell.source,
                        index: cell.index,
                    };
                    let (network, limit) = (&mut self.network, cell.lut_inputs);
                    path(
                        &self.fronts.at_pin(network, reader, bit, *input, limit),
                        cell.delay,
                    )
                });
                let paths: Vec<_> = paths.collect();
                self.network.leaf(start, paths)
            }
            Rule::Block(delay) if index == word.width => {
                let paths = inputs.iter().map(|input| path(input, *delay));
                self.network.leaf(Picoseconds(0), paths)
            }
            Rule::Block(_) => {
                let paths = inputs.iter().map(|input| path(input, Picoseconds(0)));
                self.network.leaf(Picoseconds(0), paths)
            }
            Rule::Carry(delay) => {
                let step = Picoseconds(delay.carry.0.div_ceil(u64::from(word.width)));
                let below = usize::from(index > 0);
                let (below, operands) = inputs.split_at(below.min(inputs.len()));
                let below = below.iter().map(|input| path(input, step));
                let operands = operands.iter().map(|input| path(input, delay.lowest_bit));
                self.network.leaf(Picoseconds(0), below.chain(operands))
            }
        };
        if !matches!(word.rule, Rule::Logic(_)) {
            self.leaves.push(is_signal.then_some(Bit { value, index }));
        }
        *self.state(place) = State::Done(literal);
    }

    /// The bits that a bit depends on.
    fn inputs(&mut self, Place { word: id, index }: Place) -> Result<Vec<Place>, PassFailure> {
        if let Rule::ByBit(bits) = &self.words[id.0].rule {
            let paths = bits[index as usize].paths.clone().into_iter();
            let places = paths.map(|path| {
                let word = self.word(path.source)?;
                let index = path.index;
                Ok(Place { word, index })
            });
            return places.collect();
        }
        let operands = self.words[id.0].operands.clone();
        let operands = operands.iter().map(|value| self.word(*value));
        let operands = operands.collect::<Result<Vec<_>, _>>()?;
        let width = |word: WordId| self.words[word.0].width;
        let all = |word: WordId| (0..width(word)).map(move |index| Place { word, index });
        let every = || operands.iter().copied().flat_map(all).collect();
        let same = |word: &WordId| Place { word: *word, index };
        Ok(match &self.words[id.0].rule {
            Rule::ByBit(_) => unreachable!("a cell has paths instead of operands"),
            Rule::Start(_) => Vec::new(),
            Rule::Block(_) if index < width(id) => vec![Place {
                word: id,
                index: width(id),
            }],
            Rule::Block(_) => every(),
            Rule::Carry(_) => {
                let below = index.checked_sub(1);
                let below = below.map(|index| Place { word: id, index });
                let operands = operands.iter().filter(|word| index < width(**word));
                below.into_iter().chain(operands.map(same)).collect()
            }
            Rule::Logic(function) => {
                let widths: Vec<_> = operands.iter().map(|word| width(*word)).collect();
                let bits = function.inputs(index, width(id), &widths).into_iter();
                let place = |(operand, index): (usize, u32)| Place {
                    word: operands[operand],
                    index,
                };
                bits.map(place).collect()
            }
        })
    }
}

impl Function {
    /// The bits that bit `index` of a word of `width` bits depends on, each with the place
    /// of its operand.
    pub(in crate::passes) fn inputs(
        &self,
        index: u32,
        width: u32,
        widths: &[u32],
    ) -> Vec<(usize, u32)> {
        let up_to = |limit: fn(u32, u32) -> u32| {
            let operands = widths.iter().enumerate();
            let bits = operands.flat_map(|(operand, width)| {
                (0..limit(index, *width)).map(move |index| (operand, index))
            });
            bits.collect()
        };
        let same = || (0..widths.len()).map(|operand| (operand, index)).collect();
        match self {
            Self::Constant(_) => Vec::new(),
            Self::And(_) | Self::Or | Self::Xor => same(),
            Self::Mux => vec![(0, 0), (1, index), (2, index)],
            Self::Parity | Self::Table(_) | Self::Equality { .. } | Self::Order { .. } => {
                up_to(|_, width| width)
            }
            Self::Sum { .. } => up_to(|index, _| index + 1),
            Self::Extract { low_bit } => vec![(0, low_bit + index)],
            Self::Concat => {
                let mut index = index;
                for (operand, width) in widths.iter().enumerate().rev() {
                    if index < *width {
                        return vec![(operand, index)];
                    }
                    index -= width;
                }
                unreachable!("a verified concat is as wide as its operands")
            }
            Self::Replicate => vec![(0, index % widths[0])],
            Self::Reverse => vec![(0, width - 1 - index)],
        }
    }

    /// Bit `index` of the word. `inputs` holds `widths` bits of each operand, the
    /// lowest bit first.
    pub(in crate::passes) fn build(
        &self,
        network: &mut Network,
        index: u32,
        widths: &[u32],
        inputs: &[Literal],
    ) -> Literal {
        let operands = || {
            let mut rest = inputs;
            widths.iter().map(move |width| {
                let (operand, others) = rest.split_at(*width as usize);
                rest = others;
                operand
            })
        };
        match self {
            Self::Constant(value) => Literal::constant(value.bit(index.into())),
            Self::And(inverted) => {
                let inputs = inputs.iter().zip(inverted);
                let inputs = inputs.map(|(input, inverted)| input.inverted_if(*inverted));
                network.all(inputs.collect())
            }
            Self::Or => !network.all(inputs.iter().map(|input| !*input).collect()),
            Self::Xor | Self::Parity => network.parity(inputs.to_vec()),
            Self::Mux => network.mux(inputs[0], inputs[1], inputs[2]),
            Self::Table(outputs) => lookup(network, inputs, outputs),
            Self::Equality { inverted } => {
                let (left, right) = inputs.split_at(widths[0] as usize);
                let pairs = left.iter().zip(right);
                let equal = pairs.map(|(left, right)| !network.xor(*left, *right));
                let equal = equal.collect();
                network.all(equal).inverted_if(*inverted)
            }
            Self::Order {
                swapped,
                inverted,
                signed,
            } => {
                let (left, right) = inputs.split_at(widths[0] as usize);
                let (small, large) = if *swapped {
                    (right, left)
                } else {
                    (left, right)
                };
                let mut pairs: Vec<_> = small.iter().copied().zip(large.iter().copied()).collect();
                if let Some((small, large)) = pairs.last_mut().filter(|_| *signed) {
                    std::mem::swap(small, large);
                }
                less(network, &pairs).0.inverted_if(*inverted)
            }
            Self::Sum { subtracts } => {
                let mut operands = operands();
                let first = operands.next().expect("a verified sum has operands");
                let mut sum = first.to_vec();
                for operand in operands {
                    let mut carry = Literal::constant(*subtracts);
                    for (sum, operand) in sum.iter_mut().zip(operand) {
                        let operand = operand.inverted_if(*subtracts);
                        let differs = network.xor(*sum, operand);
                        let next = network.mux(differs, carry, operand);
                        *sum = network.xor(differs, carry);
                        carry = next;
                    }
                }
                sum[index as usize]
            }
            Self::Extract { .. } | Self::Concat | Self::Replicate | Self::Reverse => inputs[0],
        }
    }
}

/// The output of a table whose first input is the most significant bit of the index.
fn lookup(network: &mut Network, inputs: &[Literal], outputs: &[bool]) -> Literal {
    let Some((select, inputs)) = inputs.split_first() else {
        return Literal::constant(outputs[0]);
    };
    let (when_false, when_true) = outputs.split_at(outputs.len() / 2);
    let when_false = lookup(network, inputs, when_false);
    let when_true = lookup(network, inputs, when_true);
    network.mux(*select, when_true, when_false)
}

/// Whether the first number of the pairs is less than the second, and whether the
/// two are equal. The lowest bits come first.
fn less(network: &mut Network, pairs: &[(Literal, Literal)]) -> (Literal, Literal) {
    if let [(small, large)] = pairs {
        return (network.and(!*small, *large), !network.xor(*small, *large));
    }
    let (low, high) = pairs.split_at(pairs.len() / 2);
    let (low_less, low_equal) = less(network, low);
    let (high_less, high_equal) = less(network, high);
    let decided_below = network.and(high_equal, low_less);
    (
        network.or(high_less, decided_below),
        network.and(high_equal, low_equal),
    )
}
