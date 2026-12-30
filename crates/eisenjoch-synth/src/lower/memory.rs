use std::borrow::Cow;
use std::collections::BTreeSet;

use super::{constant_bits, joined, literal, ModuleLowering, Place, Quoted, Value};
use crate::fold::{is_zero, Roots};
use crate::netlist::{
    extended, Bits, Cell, Clock, Memory, MemoryId, Net, NetlistModule, Position, Trit, WritePort,
};
use crate::residue::ResidueCause;
use crate::view::{Contents, Memory as MemoryView};

/// CIRCT gives a memory of one word an address of no bits.
const SMALLEST_DEPTH: u64 = 2;

/// Stands for the clock of a read in a memory that nothing writes. No read needs it, since
/// a register gives the word after a clock edge.
const NO_CLOCK: Clock = Clock {
    net: Net::LOW,
    rising: true,
};

struct ReadPort<'n> {
    result: Value,
    address: &'n [Net],
    position: Option<Position>,
}

type PlacedWrite<'n> = &'n (WritePort, Option<Position>);

struct Shape {
    depth: u64,
    width: usize,
}

impl Shape {
    fn of(memory: &Memory) -> Self {
        Self {
            depth: memory.depth.max(SMALLEST_DEPTH),
            width: memory.width,
        }
    }

    fn address_width(&self) -> usize {
        bit_length(self.depth - 1)
    }
}

fn bit_length(value: u64) -> usize {
    value.bit_width() as usize
}

fn greatest_common_divisor(a: usize, b: usize) -> usize {
    match b {
        0 => a,
        _ => greatest_common_divisor(b, a % b),
    }
}

/// Whether the lowering keeps one of the memories. The others become constants or registers.
pub(crate) fn holds_memory(module: &NetlistModule, roots: &Roots) -> bool {
    let mut memories = (0..module.memories.len()).map(MemoryId);
    memories.any(|id| stays_memory(module, roots, id))
}

/// A memory with writes that clear every word becomes registers. One without writes and
/// without contents is undefined.
fn stays_memory(module: &NetlistModule, roots: &Roots, id: MemoryId) -> bool {
    let memory = &module.memories[id.0];
    let writes = module.writes.iter().filter(|(port, _)| port.memory == id);
    let mut writes = writes.peekable();
    (writes.peek().is_some() || has_contents(memory)) && !clears_every_word(roots, memory, writes)
}

fn has_contents(memory: &Memory) -> bool {
    let mut bits = memory.contents.values().flatten();
    bits.any(|trit| *trit != Trit::Undefined)
}

/// The attributes that keep the contents on the memory.
fn contents_attributes(memory: &Memory, depth: u64) -> String {
    if !has_contents(memory) {
        return String::new();
    }
    let undefined = "x".repeat(memory.width);
    let words = (0..depth)
        .rev()
        .map(|index| match memory.contents.get(&index) {
            Some(word) => Cow::from_iter(word.iter().rev().map(|trit| match trit {
                Trit::Low => '0',
                Trit::High => '1',
                Trit::Undefined => 'x',
            })),
            None => Cow::from(&undefined),
        });
    format!(
        ", {} = {}, {} = \"{}\"",
        MemoryView::FILE,
        Contents::file_attribute(Contents::FILE),
        Contents::ATTRIBUTE,
        words.collect::<String>()
    )
}

fn clears_every_word<'n>(
    roots: &Roots,
    memory: &Memory,
    writes: impl Iterator<Item = PlacedWrite<'n>>,
) -> bool {
    let cleared = writes.filter_map(|(port, _)| constant_index(roots, memory, &port.address));
    let cleared: BTreeSet<u64> = cleared.collect();
    cleared.len() as u64 == memory.depth
}

/// The word that a constant address names, if it lies in the memory.
fn constant_index(roots: &Roots, memory: &Memory, address: &[Net]) -> Option<u64> {
    let mut value = 0i128;
    for (bit, net) in address.iter().enumerate() {
        match roots.root(*net) {
            Net::Signal(_) => return None,
            Net::HIGH => value |= 1i128.checked_shl(bit as u32)?,
            Net::Constant(_) => {}
        }
    }
    let index = u64::try_from(value - i128::from(memory.lowest_index)).ok()?;
    (index < memory.depth).then_some(index)
}

impl ModuleLowering<'_> {
    pub(super) fn lower_memory(&mut self, id: MemoryId) {
        let module = self.module;
        let memory = &module.memories[id.0];
        let writes: Vec<PlacedWrite> = module
            .writes
            .iter()
            .filter(|(port, _)| port.memory == id)
            .collect();
        let reads: Vec<ReadPort> = module
            .nodes
            .iter()
            .enumerate()
            .filter_map(|(index, node)| match &node.cell {
                Cell::MemoryRead { memory, address } if *memory == id => Some(ReadPort {
                    result: Value::Node(index),
                    address,
                    position: node.position,
                }),
                _ => None,
            })
            .collect();
        self.locate(memory.position);
        let first = writes.first().map(|(port, _)| port);
        if stays_memory(module, &self.roots, id) {
            let clock = first.map_or(NO_CLOCK, |first| first.clock);
            self.define_memory(Value::Memory(id.0), memory, clock, &writes, &reads);
            return;
        }
        if let Some(first) = first {
            if writes.iter().any(|(port, _)| port.clock != first.clock) {
                let cause = ResidueCause::ClearedMemoryClocks {
                    memory: memory.name.clone(),
                };
                self.reject(cause, memory.position);
                return;
            }
        }
        let shape = Shape::of(memory);
        let words: Vec<Value> = (0..shape.depth)
            .map(|index| match first {
                Some(first) => self.define_word(memory, &shape, index, first.clock, &writes),
                None => self.word(&vec![Net::UNDEFINED; shape.width]),
            })
            .collect();
        self.read_words(memory, &shape, &words, &reads);
    }

    fn read_words(&mut self, memory: &Memory, shape: &Shape, words: &[Value], reads: &[ReadPort]) {
        let ty = format!("i{}", shape.width);
        for read in reads {
            self.locate(read.position);
            let (address, _) = self.address(memory, shape, read.address);
            let undefined = self.word(&vec![Net::UNDEFINED; shape.width]);
            let mut choices = words.to_vec();
            choices.resize(words.len().next_power_of_two(), undefined);
            for bit in 0..shape.address_width() {
                let width = shape.address_width();
                let place = Place {
                    value: address,
                    width,
                    bit,
                };
                let select = self.extract(place, 1);
                choices = choices
                    .chunks(2)
                    .map(|pair| self.mux(select, pair[1], pair[0], &ty))
                    .collect();
            }
            let word = choices[0];
            self.define(read.result, format_args!("comb.or {word} : {ty}"));
        }
    }

    /// The word index for a Verilog address, and whether it lies in the memory
    /// where that is not certain.
    fn address(
        &mut self,
        memory: &Memory,
        shape: &Shape,
        address: &[Net],
    ) -> (Value, Option<Value>) {
        let address = self.trimmed(address);
        let wanted = shape.address_width();
        let last_index =
            u64::try_from(i128::from(memory.lowest_index) + i128::from(shape.depth) - 1);
        let width = address
            .len()
            .max(wanted)
            .max(last_index.map_or(0, bit_length));
        let word = extended(address, width, false);
        let mut offset = self.word(&word);
        if memory.lowest_index != 0 {
            let lowest = constant_bits(i64::from(memory.lowest_index) as u64, width);
            let lowest = self.word(&lowest);
            offset = self.emit(format_args!("comb.sub {offset}, {lowest} : i{width}"));
        }
        let certain = width < 64 && memory.lowest_index == 0 && {
            let largest = word.iter().rev().fold(0u64, |value, net| {
                value << 1 | u64::from(!is_zero(self.roots.root(*net)))
            });
            largest < memory.depth
        };
        let inside = (!certain).then(|| {
            let whole =
                width == bit_length(memory.depth - 1).max(1) && memory.depth.is_power_of_two();
            (!whole).then(|| {
                let depth_width = width.max(bit_length(memory.depth));
                let padded = self.widened(offset, width, depth_width);
                let depth = self.word(&constant_bits(memory.depth, depth_width));
                self.emit(format_args!(
                    "comb.icmp ult {padded}, {depth} : i{depth_width}"
                ))
            })
        });
        (self.low_bits(offset, width, wanted), inside.flatten())
    }

    fn define_memory(
        &mut self,
        array: Value,
        memory: &Memory,
        read_clock: Clock,
        writes: &[PlacedWrite],
        reads: &[ReadPort],
    ) {
        let shape = Shape::of(memory);
        let (depth, width) = (shape.depth, shape.width);
        let granularity = writes
            .iter()
            .map(|(port, _)| self.granularity(&port.enable))
            .fold(width, greatest_common_divisor);
        let masked = granularity < width;
        let ty = match masked {
            true => format!("<{depth} x {width}, mask {}>", width / granularity),
            false => format!("<{depth} x {width}>"),
        };
        let name = Quoted(&memory.name);
        let contents = contents_attributes(memory, depth);
        self.define(
            array,
            format_args!("seq.firmem 0, 1, old, port_order {{name = {name}{contents}}} : {ty}"),
        );
        for read in reads {
            self.locate(read.position);
            let (address, _) = self.address(memory, &shape, read.address);
            let clock = self.clock(read_clock);
            self.define(
                read.result,
                format_args!("seq.firmem.read_port {array}[{address}], clock {clock} : {ty}"),
            );
        }
        for (port, position) in writes {
            self.locate(*position);
            let (address, inside) = self.address(memory, &shape, &port.address);
            let clock = self.clock(port.clock);
            let data = self.word(&port.data);
            let written = match masked {
                true => None,
                false => Some(self.word(&port.enable[..1])),
            };
            let enable = [written, inside]
                .into_iter()
                .flatten()
                .reduce(|a, b| self.emit(format_args!("comb.and {a}, {b} : i1")))
                .map_or_else(String::new, |enable| format!(" enable {enable}"));
            let mask = masked.then(|| {
                let bits: Bits = port.enable.iter().step_by(granularity).copied().collect();
                format!(" mask {}", self.word(&bits))
            });
            let mask = mask.unwrap_or_default();
            let mask_type = match masked {
                true => format!(", i{}", width / granularity),
                false => String::new(),
            };
            self.perform(format_args!(
                "seq.firmem.write_port {array}[{address}] = {data}, clock {clock}{enable}{mask} : {ty}{mask_type}"
            ));
        }
    }

    fn granularity(&self, enable: &[Net]) -> usize {
        let roots: Bits = enable.iter().map(|net| self.roots.root(*net)).collect();
        (1..roots.len())
            .filter(|bit| roots[*bit] != roots[bit - 1])
            .fold(roots.len(), greatest_common_divisor)
    }

    fn define_word(
        &mut self,
        memory: &Memory,
        shape: &Shape,
        index: u64,
        clock: Clock,
        writes: &[PlacedWrite],
    ) -> Value {
        let state = Value::Word(self.temporaries);
        self.temporaries += 1;
        let mut next = state;
        for (port, position) in writes {
            self.locate(*position);
            let hit = match constant_index(&self.roots, memory, &port.address) {
                Some(written) if written == index => None,
                Some(_) => continue,
                None => {
                    let (address, inside) = self.address(memory, shape, &port.address);
                    let width = shape.address_width();
                    let wanted = self.word(&constant_bits(index, width));
                    let equal =
                        self.emit(format_args!("comb.icmp eq {address}, {wanted} : i{width}"));
                    Some(self.both(equal, inside))
                }
            };
            next = self.overwritten(shape.width, port, hit, next);
        }
        self.locate(memory.position);
        let clock = self.clock(clock);
        let preset = memory.contents.get(&index).map(|word| {
            let bits = word.iter().map(|trit| *trit == Trit::High);
            format!(" preset {}", literal(bits))
        });
        let preset = preset.unwrap_or_default();
        let name = format!("{}_{index}", memory.name);
        self.define(
            state,
            format_args!(
                "seq.firreg {next} clock {clock}{preset} {{name = {}}} : i{}",
                Quoted(&name),
                shape.width
            ),
        );
        state
    }

    fn both(&mut self, a: Value, b: Option<Value>) -> Value {
        match b {
            Some(b) => self.emit(format_args!("comb.and {a}, {b} : i1")),
            None => a,
        }
    }

    fn overwritten(
        &mut self,
        width: usize,
        port: &WritePort,
        hit: Option<Value>,
        word: Value,
    ) -> Value {
        let granularity = self.granularity(&port.enable);
        let ty = format!("i{granularity}");
        let mut lanes = Vec::new();
        for bit in (0..width).step_by(granularity) {
            let data = self.word(&port.data[bit..bit + granularity]);
            let enable = self.word(&port.enable[bit..=bit]);
            let enable = self.both(enable, hit);
            let place = Place {
                value: word,
                width,
                bit,
            };
            let kept = self.extract(place, granularity);
            lanes.push(self.mux(enable, data, kept, &ty));
        }
        if let [lane] = lanes[..] {
            return lane;
        }
        let types = joined(lanes.iter().map(|_| &ty));
        let lanes = joined(lanes.iter().rev());
        self.emit(format_args!("comb.concat {lanes} : {types}"))
    }
}
