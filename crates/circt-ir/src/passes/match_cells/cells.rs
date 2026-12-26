use std::collections::HashMap;

use num_bigint::BigUint;

use super::super::map_memories::{register_words, Outputs};
use super::super::nets::Nets;
use super::chains::{Chains, Sent};
use super::design::{nets_of, Shown, ZERO};
use super::draft::{ChainSource, Draft};
use super::{Matcher, Pattern, Site};
use crate::cell::{Cell, Declarations, Setting};
use crate::description::{InputPort, PortBit, PortId, Role};
use crate::operation::Value;
use crate::polarity::Polarity;
use crate::rewrite::Rewriter;
use crate::target::Device;
use crate::view::{Constant, HwModule};
use crate::wiring::Bit;

impl<'d, 'm> Matcher<'_, 'd, 'm> {
    /// Finds what is in front of each cell, and puts the cells into the design.
    pub(in crate::passes) fn build(
        self,
        module: HwModule<'m>,
        rewriter: &mut Rewriter<'m>,
        declarations: &mut Declarations<'m>,
        device: &Device,
    ) {
        let drafts = self.complete_all(device);
        let mut nets = Nets::default();
        let mut made: Vec<Option<Vec<Value<'m>>>> = vec![None; drafts.len()];
        for index in 0..drafts.len() {
            let mut open = vec![index];
            while let Some(index) = open.pop() {
                let before = drafts[index].before;
                match before {
                    _ if made[index].is_some() => {}
                    Some(before) if made[before].is_none() => open.extend([index, before]),
                    _ => {
                        let chain = before.map(|before| self.sent_by(&made, before));
                        let (site, draft) = (&self.sites[index], &drafts[index]);
                        let cell = self.cell(rewriter, &mut nets, site, draft, chain);
                        made[index] = Some(rewriter.instance(declarations, &site.name, &cell));
                    }
                }
            }
        }

        let inside = self.design.taken.registers.iter();
        let mut outputs: Outputs<'m> = inside.map(|bit| (*bit, ZERO)).collect();
        for (site, results) in self.sites.iter().zip(&made) {
            let results = results.as_ref().expect("every cell is made");
            let value = results[site.trunk.output];
            let mut shown = HashMap::new();
            for (index, bits) in (0..).zip(self.output(site, site.trunk.output)) {
                for bit in bits.into_iter().filter(|bit| bit.constant().is_none()) {
                    shown.entry(bit).or_insert(Bit::Signal { value, index });
                }
            }
            outputs.extend(shown);
        }
        let muxes = &self.design.muxes;
        let mut replaced = register_words(module, rewriter, &mut nets, muxes, &outputs);
        for site in &self.sites {
            for operation in [site.anchor].iter().chain(&site.followers) {
                rewriter.insert_before(*operation, *operation);
                let bits = Bit::all(rewriter.api(), operation.results()[0]);
                let bits = bits.map(|bit| outputs.get(&bit).copied().unwrap_or(ZERO));
                let word = nets.word(rewriter, &bits.collect::<Vec<_>>());
                replaced.push((*operation, word));
            }
        }
        for (operation, value) in replaced {
            unsafe { rewriter.replace(operation, value) };
        }
    }

    fn complete_all(&self, device: &Device) -> Vec<Draft<'d, 'm>> {
        let sent = self.sites.iter().map(|site| {
            let pattern = &self.patterns[site.pattern.0];
            Sent {
                pattern: site.pattern,
                length: device.chain_length(&pattern.description.name).unwrap_or(1),
                shown: match pattern.chain_output() {
                    Some(output) => self.output(site, output),
                    None => Shown::new(),
                },
            }
        });
        let mut chains = Chains::new(sent.collect());
        let mut drafts = Vec::new();
        for (index, site) in self.sites.iter().enumerate() {
            let is_claimed =
                |value: Value<'m>| self.claimed.contains(&value) && !site.covered.contains(&value);
            let draft = self.complete(
                &self.patterns[site.pattern.0],
                &site.trunk,
                &site.wants,
                &is_claimed,
                ChainSource::Cells(&chains, index),
            );
            let draft = draft.expect("the inputs of a placed cell can come from the routing");
            if let Some(before) = draft.before {
                chains.link(before, index);
            }
            drafts.push(draft);
        }
        drafts
    }

    fn output(&self, site: &Site<'d, 'm>, output: usize) -> Shown<'m> {
        let datapath = self.patterns[site.pattern.0].datapath;
        site.trunk.shown(&datapath.outputs[output].word)
    }

    fn sent_by(&self, made: &[Option<Vec<Value<'m>>>], cell: usize) -> Value<'m> {
        let results = made[cell].as_ref();
        let pattern = &self.patterns[self.sites[cell].pattern.0];
        let output = pattern.chain_output().expect("a chain has an output");
        results.expect("the cell in front is made")[output]
    }

    fn cell(
        &self,
        rewriter: &mut Rewriter<'m>,
        nets: &mut Nets<'m>,
        site: &Site<'d, 'm>,
        draft: &Draft<'d, 'm>,
        chain: Option<Value<'m>>,
    ) -> Cell<'m> {
        rewriter.insert_before(site.anchor, site.anchor);
        let pattern = &self.patterns[site.pattern.0];
        let datapath = pattern.datapath;
        let inputs = datapath.inputs.iter().enumerate().map(|(at, input)| {
            let port = PortId(at);
            let value = match chain {
                Some(chain) if Some(port) == pattern.chain_input => chain,
                _ => input_value(rewriter, nets, draft, port, input),
            };
            (input.name.clone(), value)
        });
        let outputs = datapath.outputs.iter();
        Cell {
            module: pattern.description.name.clone(),
            inputs: inputs.collect(),
            outputs: outputs
                .map(|output| (output.name.clone(), output.word.len() as u32))
                .collect(),
            parameters: parameters(pattern, draft),
        }
    }
}

pub(super) fn parameters(pattern: &Pattern<'_>, draft: &Draft<'_, '_>) -> Vec<(String, Setting)> {
    let description = pattern.description;
    let values = draft.options();
    let values = values.expect("a complete match has a value for each option");
    let options = description.options.iter().zip(values);
    let options = options.map(|(option, value)| {
        let value = Constant::new(option.width, &BigUint::from(value));
        (option.name.clone(), Setting::Integer(value))
    });
    let shape = description.shapes[pattern.shape].parameters.iter();
    let shape = shape.map(|(name, value)| {
        let value = Constant::new(u32::BITS, &BigUint::from(*value));
        (name.clone(), Setting::Integer(value))
    });
    let starts = description.starts.iter().enumerate();
    let starts = starts.map(|(at, start)| {
        let mut value = BigUint::ZERO;
        for ((_, bit), level) in draft.starts.range((at, 0)..(at + 1, 0)) {
            value.set_bit((*bit).into(), *level);
        }
        let value = Constant::new(start.width, &value);
        (start.name.clone(), Setting::Integer(value))
    });
    options.chain(shape).chain(starts).collect()
}

/// What drives an input of a cell. An input without a use keeps the registers loading.
fn input_value<'m>(
    rewriter: &Rewriter<'m>,
    nets: &mut Nets<'m>,
    draft: &Draft<'_, 'm>,
    port: PortId,
    input: &InputPort,
) -> Value<'m> {
    let pins = (0..input.width).map(|index| PortBit { port, index });
    let bits: Vec<_> = match input.role {
        Role::Data => {
            let wants = draft.inputs.get(&port);
            let mut bits = wants.map_or_else(Vec::new, |wants| nets_of(rewriter, nets, wants));
            bits.resize(input.width as usize, ZERO);
            bits
        }
        Role::Clock => pins
            .map(|pin| {
                let clock = draft.clocks.get(&pin);
                clock.map_or(ZERO, |clock| clock.literal.bit)
            })
            .collect(),
        Role::Enable { active } | Role::Reset { active } => {
            let is_enable = matches!(input.role, Role::Enable { .. });
            let polarity = match active {
                true => Polarity::Positive,
                false => Polarity::Negative,
            };
            let mut level = |pin| match draft.pins.get(&pin) {
                Some(condition) => {
                    let net = nets.condition(rewriter, condition, polarity);
                    Bit::of(rewriter.api(), net, 0)
                }
                None => Bit::Constant(is_enable == active),
            };
            pins.map(&mut level).collect()
        }
    };
    nets.word(rewriter, &bits)
}
