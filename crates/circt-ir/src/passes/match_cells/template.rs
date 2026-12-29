use std::collections::HashMap;

use super::cells::parameters;
use super::design::{Taken, Want};
use super::draft::{ChainSource, Draft, Scene};
use super::library::Pattern;
use super::Design;
use crate::cell::{Cell, Declarations, Setting};
use crate::context::Context;
use crate::description::{InputPort, PortBit, PortId, Role};
use crate::operation::Value;
use crate::passes::nets::Nets;
use crate::passes::pins::{Clause, Condition, Data, Muxes};
use crate::polarity::Polarity;
use crate::rewrite::Rewriter;
use crate::view::{Direction, HwModule};
use crate::wiring::Bit;

/// The module of a prototype.
const PROTOTYPE: &str = "prototype";
/// The input of a prototype that only the cell before it drives.
pub(in crate::passes) const PREVIOUS: &str = "previous";
/// The output of a prototype that only the next cell reads.
pub(in crate::passes) const NEXT: &str = "next";

/// A cell that computes a prototype, which is a small module `@prototype` in the form of
/// a design. A pass finds the cell once and puts it into each place of the same kind.
#[derive(Clone, Debug)]
pub(in crate::passes) struct Template {
    pub(in crate::passes) area: f64,
    /// The part of the area that needs LUT sites which can hold a memory.
    pub(in crate::passes) memory_area: f64,
    /// The controls of the cell that the prototype does not need.
    idle_controls: usize,
    module: String,
    parameters: Vec<(String, Setting)>,
    inputs: Vec<(String, Vec<Source>)>,
    outputs: Vec<(String, u32)>,
    /// The output of the cell that shows each output of the prototype.
    shown: Vec<usize>,
}

/// A bit of an input of a prototype, by the number of the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::passes) struct PrototypeBit {
    pub(in crate::passes) input: usize,
    pub(in crate::passes) index: u32,
}

/// What drives an input bit of a cell.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    Constant(bool),
    /// The level `polarity` while one of the bits is high.
    Any {
        of: Vec<PrototypeBit>,
        polarity: Polarity,
    },
}

type Inputs<'p> = HashMap<Bit<'p>, PrototypeBit>;

impl Template {
    /// The cell with the least area that computes the module `text`.
    pub(in crate::passes) fn find(
        context: &Context<'_>,
        patterns: &[Pattern<'_>],
        text: &str,
    ) -> Option<Self> {
        let module = context.parse(text).expect("a prototype is a valid design");
        let mut modules = module.hw_modules();
        let module = modules.find(|module| module.name() == PROTOTYPE);
        let module = module.expect("a prototype has its name");
        let design = Design::new(module.operation().api, Muxes::of(module));
        let found = patterns
            .iter()
            .filter_map(|pattern| Self::of(pattern, &design, module));
        found.min_by(|left, right| {
            let areas = left.area.total_cmp(&right.area);
            areas.then_with(|| left.idle_controls.cmp(&right.idle_controls))
        })
    }

    fn of<'p>(pattern: &Pattern<'_>, design: &Design<'p>, module: HwModule<'p>) -> Option<Self> {
        let bits = |value: Value<'p>| Bit::all(design.api, value).collect::<Vec<_>>();
        let ports = module.ports();
        let (inputs, outputs): (Vec<_>, Vec<_>) = ports
            .into_iter()
            .partition(|port| port.direction == Direction::Input);
        let previous = inputs.iter().find(|port| port.name == PREVIOUS);
        let previous = previous.map_or_else(Vec::new, |port| bits(port.value));
        let known = inputs.iter().enumerate().flat_map(|(input, port)| {
            let bits = bits(port.value).into_iter().zip(0..);
            bits.map(move |(bit, index)| (bit, PrototypeBit { input, index }))
        });
        let known: Inputs<'p> = known.collect();
        let wants: Vec<_> = outputs
            .iter()
            .map(|port| (port.name == NEXT, bits(port.value)))
            .collect();
        let scene = Scene {
            pattern,
            design,
            known: &HashMap::new(),
            own: &Taken::default(),
            is_claimed: &|_| false,
            chain: ChainSource::Word(&previous),
        };
        let found = placements(pattern, &wants).into_iter().find_map(|shown| {
            let mut draft = Draft::new(pattern);
            let mut places = shown.iter().zip(&wants);
            let fits = places.all(|(output, (_, word))| {
                let output = &pattern.datapath.outputs[*output].word;
                let wants: Vec<Want<'p>> = word.iter().map(|bit| Some(Data::Bit(*bit))).collect();
                draft.want(output, &wants, false)
            });
            let draft = fits.then(|| draft.complete(&scene))??;
            Some((draft, shown))
        });
        let (draft, shown) = found?;
        let inputs = pattern.datapath.inputs.iter().enumerate();
        let inputs = inputs.map(|(at, input)| {
            let sources = sources(&draft, PortId(at), input, &known)?;
            Some((input.name.clone(), sources))
        });
        let outputs = pattern.datapath.outputs.iter();
        let footprint = pattern.footprint();
        Some(Self {
            area: footprint.area,
            memory_area: footprint.memory_area,
            idle_controls: idle_controls(pattern, &draft),
            module: pattern.description.name.clone(),
            parameters: parameters(pattern, &draft),
            inputs: inputs.collect::<Option<_>>()?,
            outputs: outputs
                .map(|output| (output.name.clone(), output.word.len() as u32))
                .collect(),
            shown,
        })
    }

    /// Whether an input of the cell acts while any of the bits is high.
    pub(in crate::passes) fn joins(&self, bits: &[PrototypeBit]) -> bool {
        let mut sources = self.inputs.iter().flat_map(|(_, sources)| sources);
        sources.any(|source| matches!(source, Source::Any { of, .. } if of == bits))
    }

    /// Puts the cell into a design. `net` gives the bit that has a level while one of the
    /// bits of the prototype is high. Returns a value for each output of the prototype,
    /// which can be wider than the output.
    pub(in crate::passes) fn place<'m>(
        &self,
        rewriter: &Rewriter<'m>,
        declarations: &mut Declarations<'m>,
        nets: &mut Nets<'m>,
        name: &str,
        mut net: impl FnMut(&Rewriter<'m>, &mut Nets<'m>, &[PrototypeBit], Polarity) -> Bit<'m>,
    ) -> Vec<Value<'m>> {
        let inputs = self.inputs.iter().map(|(name, sources)| {
            let bits = sources.iter().map(|source| match source {
                Source::Constant(level) => Bit::Constant(*level),
                Source::Any { of, polarity } => net(rewriter, nets, of, *polarity),
            });
            let bits: Vec<_> = bits.collect();
            (name.clone(), nets.word(rewriter, &bits))
        });
        let cell = Cell {
            module: self.module.clone(),
            inputs: inputs.collect(),
            outputs: self.outputs.clone(),
            parameters: self.parameters.clone(),
        };
        let results = rewriter.instance(declarations, name, &cell);
        self.shown.iter().map(|output| results[*output]).collect()
    }
}

/// The ways to give each word an output of the cell that is as wide.
fn placements(pattern: &Pattern<'_>, wants: &[(bool, Vec<Bit<'_>>)]) -> Vec<Vec<usize>> {
    let mut placements = vec![Vec::new()];
    for (is_next, word) in wants {
        let outputs: Vec<_> = match is_next {
            true => pattern.chain_output().into_iter().collect(),
            false => pattern.free_outputs().map(|(output, _)| output).collect(),
        };
        let fits = |output: &usize| pattern.datapath.outputs[*output].word.len() >= word.len();
        let longer = placements.iter().flat_map(|placement: &Vec<usize>| {
            let free = outputs.iter().copied().filter(fits);
            let free = free.filter(|output| !placement.contains(output));
            free.map(|output| [placement.as_slice(), &[output]].concat())
                .collect::<Vec<_>>()
        });
        placements = longer.collect();
    }
    placements
}

fn idle_controls(pattern: &Pattern<'_>, draft: &Draft<'_, '_>) -> usize {
    let inputs = pattern.datapath.inputs.iter().enumerate();
    let controls =
        inputs.filter(|(_, input)| matches!(input.role, Role::Enable { .. } | Role::Reset { .. }));
    let is_idle = |port: PortId| {
        let first = PortBit { port, index: 0 };
        draft.pins.get(&first).is_none_or(|condition| {
            condition.is_empty() || condition.iter().any(|product| product.is_empty())
        })
    };
    controls.filter(|(at, _)| is_idle(PortId(*at))).count()
}

/// What drives the bits of an input, or `None` if it needs logic in front of it.
fn sources<'p>(
    draft: &Draft<'_, 'p>,
    port: PortId,
    input: &InputPort,
    known: &Inputs<'p>,
) -> Option<Vec<Source>> {
    let positive = |bit: &Bit<'p>| {
        Some(match bit {
            Bit::Constant(level) => Source::Constant(*level),
            Bit::Signal { .. } => Source::Any {
                of: vec![*known.get(bit)?],
                polarity: Polarity::Positive,
            },
        })
    };
    let bits = (0..input.width).map(|index| {
        let pin = PortBit { port, index };
        match input.role {
            Role::Data => {
                let word = draft.inputs.get(&port);
                match word.and_then(|word| word.get(index as usize)?.as_ref()) {
                    None => Some(Source::Constant(false)),
                    Some(Data::Bit(bit)) => positive(bit),
                    Some(Data::Mux { .. }) => None,
                }
            }
            Role::Clock => match draft.clocks.get(&pin) {
                None => Some(Source::Constant(false)),
                Some(clock) => positive(&clock.literal.bit),
            },
            Role::Enable { active } | Role::Reset { active } => {
                let is_enable = matches!(input.role, Role::Enable { .. });
                let never = Condition::new();
                match draft.pins.get(&pin) {
                    None => Some(Source::Constant(is_enable == active)),
                    Some(condition) if *condition == never => Some(Source::Constant(!active)),
                    Some(condition) if condition.iter().any(Vec::is_empty) => {
                        Some(Source::Constant(active))
                    }
                    Some(condition) => {
                        let of = condition.iter().map(|product| match product.as_slice() {
                            [Clause(literals)] => match literals.as_slice() {
                                [literal] if literal.active => known.get(&literal.bit).copied(),
                                _ => None,
                            },
                            _ => None,
                        });
                        let polarity = match active {
                            true => Polarity::Positive,
                            false => Polarity::Negative,
                        };
                        let of = of.collect::<Option<_>>()?;
                        Some(Source::Any { of, polarity })
                    }
                }
            }
        }
    });
    bits.collect()
}
