mod chains;
mod selection;

use std::collections::HashMap;
use std::sync::Arc;

use num_bigint::BigUint;

use super::legalize_registers::{bit_name, shared_bits};
use super::map_memories::{register_words, Outputs};
use super::nets::Nets;
use super::pins::Muxes;
use crate::cell::{Cell, Declarations, Setting};
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::register_type::Polarity;
use crate::rewrite::{rewrite_module, Rewriter};
use crate::technology::shift_register::{ShiftRegister, Starts, Tap};
use crate::technology::Technology;
use crate::view::{Constant, Design, HwModule, OpKind};
use crate::wiring::Bit;
use chains::Stages;
use selection::{Selection, Selector};

/// Makes generic shift registers of the technology from rows of register bits that load
/// at the same time, have no reset and have no other reader than the next one. The
/// output shows the last stage, or the stage that a tap selects. The registers stay in a
/// technology without a shift register.
#[derive(Clone)]
pub(super) struct MapShiftRegisters {
    technology: Arc<Technology>,
}

impl Pass for MapShiftRegisters {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "map-shift-registers";
    const SUMMARY: &'static str =
        "Map rows of registers to the generic shift register of the technology";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            technology: setup.technology()?,
        })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let Some(library) = &self.technology.shift_register else {
            return Ok(());
        };
        let mut declarations = Declarations::of(&design);
        for module in design.modules() {
            rewrite_module(module, |rewriter| {
                let shared = share_bits(module, rewriter);
                shared.map(|()| map_module(module, library, &mut declarations, rewriter))
            })?;
        }
        Ok(())
    }
}

/// The stages of one cell, the first one at the input.
struct Chain<'m> {
    stages: Vec<Bit<'m>>,
    selection: Option<Selection<'m>>,
}

/// Leaves one register bit of those that are equal and none for a constant, so that no
/// two cells hold the same row and no cell hides a constant.
fn share_bits<'m>(module: HwModule<'m>, rewriter: &mut Rewriter<'m>) -> Result<(), PassFailure> {
    let muxes = Muxes::of(module);
    let shared = shared_bits(module, rewriter, &muxes)?;
    let mut nets = Nets::default();
    for (operation, word) in register_words(module, rewriter, &mut nets, &muxes, &shared) {
        unsafe { rewriter.replace(operation, word) };
    }
    Ok(())
}

fn map_module<'m>(
    module: HwModule<'m>,
    library: &ShiftRegister,
    declarations: &mut Declarations<'m>,
    rewriter: &mut Rewriter<'m>,
) {
    let muxes = Muxes::of(module);
    let stages = Stages::of(module, &muxes, library);
    let rows = stages.rows();
    let chains = rows.iter().flat_map(|row| cut(&stages, library, row));
    let chains: Vec<_> = chains.collect();
    let mut nets = Nets::default();
    let mut outputs = Outputs::new();
    let mut selected: HashMap<Bit<'m>, Bit<'m>> = HashMap::new();
    for chain in &chains {
        let cell = make_cell(rewriter, &mut nets, declarations, library, &stages, chain);
        let output = Bit::of(rewriter.api(), cell, 0);
        outputs.extend(chain.stages.iter().map(|bit| (*bit, Bit::Constant(false))));
        match &chain.selection {
            Some(selection) => {
                selected.insert(selection.root, output);
            }
            None => {
                let last = chain.stages.last().expect("a chain has stages");
                outputs.insert(*last, output);
            }
        }
    }
    let mut replaced = register_words(module, rewriter, &mut nets, &muxes, &outputs);
    replaced.extend(selected_words(module, rewriter, &mut nets, &selected));
    for (operation, word) in replaced {
        unsafe { rewriter.replace(operation, word) };
    }
}

/// Cuts a row behind each stage that something else reads. A selection takes the end of
/// the row in one piece.
fn cut<'m>(stages: &Stages<'m>, library: &ShiftRegister, row: &[Bit<'m>]) -> Vec<Chain<'m>> {
    let mut chains = Vec::new();
    let mut add = |stages: &[Bit<'m>], selection| {
        if stages.len() >= library.minimum {
            chains.push(Chain {
                stages: stages.to_vec(),
                selection,
            });
        }
    };
    let read = |stage: &usize| !stages.uses(row[*stage]).others.is_empty();
    let selection = match library.tap {
        Tap::Variable => (0..row.len())
            .find(read)
            .and_then(|first| Selector::new(stages, row).from(first)),
        Tap::Fixed => None,
    };
    let end = selection
        .as_ref()
        .map_or(row.len(), |selection| selection.first);
    let mut first = 0;
    for last in 0..end {
        if last + 1 == end || !stages.is_inside(row[last]) {
            add(&row[first..=last], None);
            first = last + 1;
        }
    }
    if selection.is_some() {
        add(&row[end..], selection);
    }
    chains
}

fn make_cell<'m>(
    rewriter: &mut Rewriter<'m>,
    nets: &mut Nets<'m>,
    declarations: &mut Declarations<'m>,
    library: &ShiftRegister,
    stages: &Stages<'m>,
    chain: &Chain<'m>,
) -> Value<'m> {
    let depth = chain.stages.len();
    let first = stages.stage(chain.stages[0]);
    let (origin, name) = register_of(rewriter, chain.stages[depth - 1]);
    rewriter.insert_before(origin, origin);
    let load = &first.load;
    let mut inputs = vec![
        ("C", nets.bit(rewriter, load.clock.bit)),
        ("D", nets.data(rewriter, &first.data)),
    ];
    if library.has_enable {
        let enable = vec![load.enable.clone()];
        inputs.push(("E", nets.condition(rewriter, &enable, Polarity::Positive)));
    }
    if library.tap == Tap::Variable {
        inputs.push(("L", tap(rewriter, nets, chain)));
    }
    let integer = |value: usize| Setting::Integer(Constant::new(32, &BigUint::from(value)));
    let mut parameters = vec![
        ("DEPTH", integer(depth)),
        ("CLKPOL", integer(load.clock.active.into())),
    ];
    if library.starts == Some(Starts::Any) {
        let mut starts = BigUint::ZERO;
        for (stage, bit) in (0..).zip(&chain.stages) {
            starts.set_bit(stage, stages.stage(*bit).start == Some(true));
        }
        let starts = Constant::new(depth as u32, &starts);
        parameters.push(("INIT", Setting::Integer(starts)));
    }
    let cell = Cell {
        module: library.cell.clone(),
        inputs: named(inputs),
        outputs: vec![("Q".to_owned(), 1)],
        parameters: named(parameters),
    };
    rewriter.instance(declarations, &name, &cell)[0]
}

fn named<T>(entries: Vec<(&str, T)>) -> Vec<(String, T)> {
    let entries = entries.into_iter();
    entries
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

/// The register that holds a bit, and the name of the bit.
fn register_of<'m>(rewriter: &Rewriter<'m>, bit: Bit<'m>) -> (Operation<'m>, String) {
    let api = rewriter.api();
    let Bit::Signal { value, index } = bit else {
        unreachable!("a stage is the bit of a register")
    };
    let origin = value.defining_operation(api);
    let origin = origin.expect("a stage is the bit of a register");
    let Some(OpKind::Register(register)) = OpKind::read(origin) else {
        unreachable!("a stage is the bit of a register")
    };
    let name = register.name.filter(|name| !name.is_empty());
    let name = bit_name(name.unwrap_or("register"), index, value.width(api));
    (origin, name)
}

/// The number of the stage that the output shows, counted from the input.
fn tap<'m>(rewriter: &Rewriter<'m>, nets: &mut Nets<'m>, chain: &Chain<'m>) -> Value<'m> {
    let last = chain.stages.len() - 1;
    match &chain.selection {
        Some(selection) => {
            let bits = selection.tap.iter().rev();
            let bits: Vec<_> = bits.map(|bit| nets.data(rewriter, bit)).collect();
            match bits[..] {
                [bit] => bit,
                _ => rewriter.concat(&bits),
            }
        }
        None => rewriter.constant(last.ilog2() + 1, &BigUint::from(last)),
    }
}

/// The ops whose results show a tap, with the words that replace them. A copy of the op
/// makes the bits that show something else.
fn selected_words<'m>(
    module: HwModule<'m>,
    rewriter: &mut Rewriter<'m>,
    nets: &mut Nets<'m>,
    selected: &HashMap<Bit<'m>, Bit<'m>>,
) -> Vec<(Operation<'m>, Value<'m>)> {
    let mut words = Vec::new();
    for operation in module.operation().body() {
        if !matches!(
            OpKind::read(operation),
            Some(OpKind::Mux | OpKind::ArrayGet)
        ) {
            continue;
        }
        let result = operation.results()[0];
        let width = result.width(rewriter.api());
        let shown: Vec<_> = (0..width)
            .map(|index| {
                selected.get(&Bit::Signal {
                    value: result,
                    index,
                })
            })
            .collect();
        if shown.iter().all(Option::is_none) {
            continue;
        }
        rewriter.insert_before(operation, operation);
        let copy = (shown.iter().any(Option::is_none)).then(|| rewriter.copy(operation));
        let word: Vec<_> = (0..)
            .zip(shown)
            .map(|(index, output)| match (output, copy) {
                (Some(output), _) => *output,
                (None, Some(copy)) => Bit::Signal {
                    value: copy.results()[0],
                    index,
                },
                (None, None) => unreachable!("a copy exists if a bit shows something else"),
            })
            .collect();
        words.push((operation, nets.word(rewriter, &word)));
    }
    words
}
