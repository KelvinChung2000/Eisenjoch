use std::collections::{BTreeMap, HashMap, HashSet};

use crate::cycle::combinational_cycles;
use crate::fold::Roots;
use crate::netlist::{Bits, Cell, Driver, Net, NetlistModule, Node, Position, Signal};

/// Turns every declared signal that multiplexers feed back to itself into a
/// latch. The multiplexers then compute when it opens and what it takes.
pub(crate) fn recover_latches(module: &mut NetlistModule) -> Result<Roots, Signal> {
    let roots = Roots::of(module)?;
    if combinational_cycles(module, &roots).is_empty() {
        return Ok(roots);
    }
    let declared = declared_roots(module, &roots);
    for word in held_words(module, &roots, &declared) {
        Extraction {
            module,
            roots: &roots,
            declared: &declared,
            bits: &word.bits,
            arms: HashMap::new(),
        }
        .replace(&word);
    }
    Roots::of(module)
}

/// Bits of one declared signal that one multiplexer drives.
struct HeldWord {
    name: String,
    position: Option<Position>,
    node: usize,
    bits: Vec<Signal>,
}

fn declared_roots(module: &NetlistModule, roots: &Roots) -> HashSet<Signal> {
    let bits = module.signals.iter().flat_map(|named| &named.bits);
    bits.filter_map(|bit| root_signal(roots, *bit)).collect()
}

fn root_signal(roots: &Roots, signal: Signal) -> Option<Signal> {
    match roots.root(Net::Signal(signal)) {
        Net::Signal(root) => Some(root),
        Net::Constant(_) => None,
    }
}

fn held_words(module: &NetlistModule, roots: &Roots, declared: &HashSet<Signal>) -> Vec<HeldWord> {
    let mut words: Vec<HeldWord> = Vec::new();
    let mut claimed = HashSet::new();
    for named in &module.signals {
        let first = words.len();
        for signal in named.bits.iter().filter_map(|bit| root_signal(roots, *bit)) {
            let Some((node, _)) = module.multiplexer(signal) else {
                continue;
            };
            if claimed.contains(&signal) || !reaches(module, roots, declared, signal, signal) {
                continue;
            }
            claimed.insert(signal);
            match words[first..].iter_mut().find(|word| word.node == node) {
                Some(word) => word.bits.push(signal),
                None => words.push(HeldWord {
                    name: named.name.clone(),
                    position: named.position,
                    node,
                    bits: vec![signal],
                }),
            }
        }
    }
    words
}

/// Whether multiplexer arms lead from `start` to `held` without passing another
/// declared signal.
fn reaches(
    module: &NetlistModule,
    roots: &Roots,
    declared: &HashSet<Signal>,
    start: Signal,
    held: Signal,
) -> bool {
    let mut visited = HashSet::new();
    let mut pending = vec![start];
    while let Some(signal) = pending.pop() {
        let Some((low, high)) = module.arms(signal) else {
            continue;
        };
        for next in [low, high] {
            let Net::Signal(next) = roots.root(next) else {
                continue;
            };
            if next == held {
                return true;
            }
            if !declared.contains(&next) && visited.insert(next) {
                pending.push(next);
            }
        }
    }
    false
}

/// When a latch bit opens and what it takes.
#[derive(Clone, Copy)]
struct Load {
    enable: Net,
    data: Net,
}

impl Load {
    const HOLD: Self = Self {
        enable: Net::LOW,
        data: Net::UNDEFINED,
    };

    fn taking(data: Net) -> Self {
        Self {
            enable: Net::HIGH,
            data,
        }
    }
}

/// A net, and the index of the held bit whose value it helps to choose.
type Choice = (usize, Net);

struct Extraction<'e> {
    module: &'e mut NetlistModule,
    roots: &'e Roots,
    declared: &'e HashSet<Signal>,
    bits: &'e [Signal],
    arms: HashMap<Vec<Choice>, Vec<Load>>,
}

impl Extraction<'_> {
    fn replace(mut self, word: &HeldWord) {
        let choices: Vec<Choice> = self
            .bits
            .iter()
            .map(|bit| Net::Signal(*bit))
            .enumerate()
            .collect();
        let loads = self.load_of_node(word.node, &choices);
        let latch = self.module.nodes.len();
        self.module.nodes.push(Node {
            cell: Cell::Latch {
                name: word.name.clone(),
                enable: loads.iter().map(|load| load.enable).collect(),
                data: loads.iter().map(|load| load.data).collect(),
            },
            outputs: word.bits.clone(),
            position: word.position,
        });
        for (index, signal) in word.bits.iter().enumerate() {
            let old = self.module.driver(*signal);
            let unused = self.module.add_signal(old);
            if let Driver::Node { node, bit } = old {
                self.module.nodes[node].outputs[bit] = unused;
            }
            self.module.drivers[signal.0 as usize] = Driver::Node {
                node: latch,
                bit: index,
            };
        }
    }

    fn loads(&mut self, choices: &[Choice]) -> Vec<Load> {
        let choices: Vec<Choice> = choices
            .iter()
            .map(|(index, net)| (*index, self.roots.root(*net)))
            .collect();
        if let Some(loads) = self.arms.get(&choices) {
            return loads.clone();
        }
        let mut loads: Vec<Load> = Vec::with_capacity(choices.len());
        let mut nodes: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (place, (index, net)) in choices.iter().enumerate() {
            loads.push(Load::taking(*net));
            let Net::Signal(signal) = *net else { continue };
            if signal == self.bits[*index] {
                loads[place] = Load::HOLD;
            } else if self.leads_to(signal, self.bits[*index]) {
                let (node, _) = self
                    .module
                    .multiplexer(signal)
                    .expect("only a multiplexer leads on");
                nodes.entry(node).or_default().push(place);
            }
        }
        for (node, places) in nodes {
            let members: Vec<Choice> = places.iter().map(|place| choices[*place]).collect();
            for (place, load) in places.into_iter().zip(self.load_of_node(node, &members)) {
                loads[place] = load;
            }
        }
        self.arms.insert(choices, loads.clone());
        loads
    }

    fn load_of_node(&mut self, node: usize, choices: &[Choice]) -> Vec<Load> {
        let Node { cell, position, .. } = self.module.nodes[node].clone();
        let Cell::Mux { select, low, high } = cell else {
            unreachable!("only a multiplexer holds a value");
        };
        let bits: Vec<(usize, usize)> = choices
            .iter()
            .filter_map(|(index, net)| match net {
                Net::Signal(signal) => Some((*index, self.module.multiplexer(*signal)?.1)),
                Net::Constant(_) => None,
            })
            .collect();
        let arm = |arm: &Bits| -> Vec<Choice> {
            bits.iter()
                .map(|(index, bit)| (*index, arm[*bit]))
                .collect()
        };
        let low = self.loads(&arm(&low));
        let high = self.loads(&arm(&high));
        let select: Bits = bits.iter().map(|(_, bit)| select[*bit]).collect();
        let mut choose = |part: fn(&Load) -> Net| {
            let cell = Cell::Mux {
                select: select.clone(),
                low: low.iter().map(part).collect(),
                high: high.iter().map(part).collect(),
            };
            self.module.add_node(cell, select.len(), position)
        };
        let enables = choose(|load| load.enable);
        let data = choose(|load| load.data);
        enables
            .into_iter()
            .zip(data)
            .map(|(enable, data)| Load { enable, data })
            .collect()
    }

    fn leads_to(&self, signal: Signal, held: Signal) -> bool {
        !self.declared.contains(&signal)
            && self.module.arms(signal).is_some()
            && reaches(self.module, self.roots, self.declared, signal, held)
    }
}
