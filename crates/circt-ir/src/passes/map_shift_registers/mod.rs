mod cells;
mod chains;
mod selection;

use std::collections::HashMap;
use std::sync::Arc;

use super::legalize_registers::{bit_name, shared_bits};
use super::map_memories::{register_words, Outputs};
use super::match_cells::{Pattern, PrototypeBit};
use super::nets::Nets;
use super::pins::Muxes;
use crate::cell::Declarations;
use crate::context::Context;
use crate::description::operator::Operator;
use crate::estimate::DesignResources;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::target::{Blocks, Resources, Sites, TargetCosts};
use crate::technology::Technology;
use crate::view::{Design, HwModule, OpKind};
use crate::wiring::Bit;
use crate::Circt;
use cells::{Cells, Control, Piece, View, CLOCK, DATA, ENABLE, TAP};
use chains::Stages;
use selection::{Selection, Selector};

/// Puts rows of register bits into the described cells that hold such rows. The bits load
/// at the same time, have no reset and have no other reader than the next one. The output
/// shows the last stage, or the stage that a tap selects. A row stays in registers where
/// flip-flops take less area.
#[derive(Clone)]
pub(super) struct MapShiftRegisters {
    costs: Arc<dyn TargetCosts>,
    technology: Arc<Technology>,
}

impl Pass for MapShiftRegisters {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "map-shift-registers";
    const SUMMARY: &'static str =
        "Map rows of registers to the shift registers that the technology describes";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            costs: setup.costs(),
            technology: setup.technology()?,
        })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let api = design.operation().api;
        let descriptions = self.technology.cells.operators(api, &self.costs);
        let descriptions = descriptions.map_err(crate::Error::from)?;
        let mut patterns = Pattern::all(descriptions, self.costs.device());
        patterns.retain(|pattern| matches!(pattern.operator(), None | Some(Operator::Mux)));
        let circt = Circt { api };
        let context = Context::new(&circt, Arc::clone(&self.costs));
        let mut cells = Cells::new(&context, &patterns);
        if cells.is_empty() {
            return Ok(());
        }
        let mut declarations = Declarations::of(&design);
        let mut resources = DesignResources::of_memories(&design, &*self.costs)?;
        for module in design.modules() {
            rewrite_module(module, |rewriter| {
                share_bits(module, rewriter)?;
                map_module(
                    module,
                    &mut cells,
                    &mut resources,
                    &mut declarations,
                    rewriter,
                )
            })?;
        }
        Ok(())
    }
}

/// The stages of one cell, the first one at the input.
struct Chain<'m> {
    stages: Vec<Bit<'m>>,
    piece: Piece,
}

/// The cells for stages with one load, and what selects among them.
struct Chains<'m> {
    chains: Vec<Chain<'m>>,
    selection: Option<Selection<'m>>,
}

impl Chains<'_> {
    /// The LUT sites with a memory that the cells take.
    fn memory_sites(&self) -> f64 {
        let chains = self.chains.iter();
        chains.map(|chain| chain.piece.memory_sites()).sum()
    }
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
    cells: &mut Cells<'_>,
    resources: &mut DesignResources<'m>,
    declarations: &mut Declarations<'m>,
    rewriter: &mut Rewriter<'m>,
) -> Result<(), PassFailure> {
    let muxes = Muxes::of(module);
    let stages = Stages::of(module, &muxes);
    let mut covered = Vec::new();
    for row in stages.rows() {
        let Sites(free_sites) = resources.free_in_each(module).memory_sites;
        let chains = cut(&stages, cells, &row, free_sites as f64)?;
        let sites: f64 = chains.iter().map(Chains::memory_sites).sum();
        let sites = Sites(sites.ceil() as u64);
        let taken = Resources {
            sites,
            memory_sites: sites,
            blocks: Blocks::NONE,
        };
        resources.hold_memory(module, taken);
        covered.extend(chains);
    }
    let mut nets = Nets::default();
    let mut outputs = Outputs::new();
    let mut selected: HashMap<Bit<'m>, Bit<'m>> = HashMap::new();
    for Chains { chains, selection } in &covered {
        let mut taps = Vec::with_capacity(chains.len());
        for chain in chains {
            let selection = selection.as_ref();
            let results = make_cell(rewriter, &mut nets, declarations, &stages, chain, selection);
            let shown: Vec<_> = results
                .iter()
                .map(|result| Bit::of(rewriter.api(), *result, 0))
                .collect();
            outputs.extend(chain.stages.iter().map(|bit| (*bit, Bit::Constant(false))));
            let last = chain.stages.last().expect("a chain has stages");
            match (selection, chain.piece.view) {
                (None, _) => {
                    outputs.insert(*last, shown[0]);
                }
                (Some(_), View::TapAndLast) => {
                    taps.push(shown[0]);
                    outputs.insert(*last, shown[1]);
                }
                (Some(_), _) => taps.push(shown[0]),
            }
        }
        if let Some(selection) = selection {
            let depth = chains[0].stages.len().next_power_of_two();
            let high = selection.tap.get(depth.ilog2() as usize..);
            let high = high.unwrap_or_default().iter();
            let high: Vec<_> = high.map(|bit| nets.data(rewriter, bit)).collect();
            let taps = taps.iter().map(|tap| nets.bit(rewriter, *tap)).collect();
            let output = chosen(rewriter, taps, &high);
            selected.insert(selection.root, Bit::of(rewriter.api(), output, 0));
        }
    }
    let mut replaced = register_words(module, rewriter, &mut nets, &muxes, &outputs);
    replaced.extend(selected_words(module, rewriter, &mut nets, &selected));
    for (operation, word) in replaced {
        unsafe { rewriter.replace(operation, word) };
    }
    Ok(())
}

/// The output with the number at `selects`, whose least significant bit is the first.
fn chosen<'m>(
    rewriter: &Rewriter<'m>,
    mut outputs: Vec<Value<'m>>,
    selects: &[Value<'m>],
) -> Value<'m> {
    for select in selects {
        let pairs = outputs.chunks(2).map(|pair| match *pair {
            [low, high] => rewriter.mux(*select, high, low),
            _ => pair[0],
        });
        outputs = pairs.collect();
    }
    outputs[0]
}

/// Cuts a row behind each stage that something else reads, and covers the parts with
/// cells for at most `free_sites`. A selection takes the end of the row in one piece.
fn cut<'m>(
    stages: &Stages<'m>,
    cells: &mut Cells<'_>,
    row: &[Bit<'m>],
    mut free_sites: f64,
) -> Result<Vec<Chains<'m>>, PassFailure> {
    let load = &stages.stage(row[0]).load;
    let control = Control {
        is_clock_inverted: !load.clock.active,
        has_enable: !load.enable.is_empty(),
    };
    let starts: Vec<_> = row.iter().map(|bit| stages.stage(*bit).start).collect();
    let chains = |first: usize, pieces: Vec<Piece>, selection| {
        let pieces = pieces.into_iter().map(|piece| {
            let from = first + piece.first;
            Chain {
                stages: row[from..from + piece.length].to_vec(),
                piece,
            }
        });
        Chains {
            chains: pieces.collect(),
            selection,
        }
    };
    let mut covered = Vec::new();
    let mut end = row.len();
    let read = (0..row.len()).find(|stage| !stages.uses(row[*stage]).others.is_empty());
    let selection = read.and_then(|first| Selector::new(stages, row).from(first));
    if let Some(selection) = selection {
        if let Some(pieces) = cells.select(control, &starts[selection.first..], &mut free_sites)? {
            end = selection.first;
            covered.push(chains(end, pieces, Some(selection)));
        }
    }
    let mut first = 0;
    for last in 0..end {
        if last + 1 == end || !stages.is_inside(row[last]) {
            let pieces = cells.cover(control, &starts[first..=last], &mut free_sites)?;
            covered.push(chains(first, pieces, None));
            first = last + 1;
        }
    }
    Ok(covered)
}

/// Makes a cell for the stages of a chain. Returns what the view of the cell shows.
fn make_cell<'m>(
    rewriter: &mut Rewriter<'m>,
    nets: &mut Nets<'m>,
    declarations: &mut Declarations<'m>,
    stages: &Stages<'m>,
    chain: &Chain<'m>,
    selection: Option<&Selection<'m>>,
) -> Vec<Value<'m>> {
    let Chain {
        stages: held,
        piece,
    } = chain;
    let first = stages.stage(held[0]);
    let (origin, name) = register_of(rewriter, held[held.len() - 1]);
    rewriter.insert_before(origin, origin);
    let api = rewriter.api();
    let enable = vec![first.load.enable.clone()];
    let last = held.len() - 1;
    let net = |rewriter: &Rewriter<'m>, nets: &mut Nets<'m>, bits: &[PrototypeBit], polarity| {
        let value = match bits {
            [CLOCK] if piece.cell.inverts_clock => {
                let clock = nets.bit(rewriter, first.load.clock.bit);
                nets.inverted(rewriter, clock)
            }
            [CLOCK] => return first.load.clock.bit,
            [DATA] => nets.data(rewriter, &first.data),
            [ENABLE] => nets.condition(rewriter, &enable, polarity),
            [PrototypeBit { input: TAP, index }] => match selection {
                None => return Bit::Constant(last >> index & 1 == 1),
                Some(selection) => match selection.tap.get(*index as usize) {
                    None => return Bit::Constant(false),
                    Some(bit) => nets.data(rewriter, bit),
                },
            },
            _ => unreachable!("a row has no other inputs"),
        };
        Bit::of(api, value, 0)
    };
    let cell = &piece.cell.template;
    cell.place(rewriter, declarations, nets, &name, net)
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
