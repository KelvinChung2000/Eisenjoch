use std::collections::HashMap;

use crate::netlist::{
    Cell, Comparison, Connective, Driver, Net, NetlistModule, Reduction, Signal, Trit,
};

/// The representative of every net, after folding connections and the cells
/// whose output bits equal another net.
pub(crate) struct Roots(Vec<Net>);

impl Roots {
    /// Fails with a signal that connections alone drive in a circle.
    pub(crate) fn of(module: &NetlistModule) -> Result<Self, Signal> {
        let mut roots = Self::of_connections(module)?;
        while roots.fold_cells(module) {}
        Ok(roots)
    }

    pub(crate) fn root(&self, net: Net) -> Net {
        let mut net = net;
        while let Net::Signal(signal) = net {
            let next = self.0[signal.0 as usize];
            if next == net {
                return net;
            }
            net = next;
        }
        net
    }

    pub(crate) fn is_root(&self, signal: Signal) -> bool {
        self.root(Net::Signal(signal)) == Net::Signal(signal)
    }

    fn of_connections(module: &NetlistModule) -> Result<Self, Signal> {
        let parent = |index: usize| match module.drivers[index] {
            Driver::Undriven => Net::UNDEFINED,
            Driver::Net(net) => net,
            _ => Net::Signal(Signal(index as u32)),
        };
        let parents: Vec<Net> = (0..module.drivers.len()).map(parent).collect();
        let mut roots: Vec<Option<Net>> = vec![None; parents.len()];
        for index in 0..parents.len() {
            let start = Net::Signal(Signal(index as u32));
            let mut path = Vec::new();
            let mut net = start;
            let root = loop {
                let Net::Signal(signal) = net else { break net };
                let position = signal.0 as usize;
                if let Some(root) = roots[position] {
                    break root;
                }
                if parents[position] == net {
                    break net;
                }
                path.push(position);
                if path.len() > parents.len() {
                    return Err(signal);
                }
                net = parents[position];
            };
            for position in path {
                roots[position] = Some(root);
            }
            roots[index] = Some(root);
        }
        Ok(Self(roots.into_iter().flatten().collect()))
    }

    fn alias(&mut self, signal: Signal, target: Net) -> bool {
        let target = self.root(target);
        if !self.is_root(signal) || target == Net::Signal(signal) {
            return false;
        }
        self.0[signal.0 as usize] = target;
        true
    }

    fn fold_cells(&mut self, module: &NetlistModule) -> bool {
        let mut changed = false;
        let mut muxes = HashMap::new();
        for node in &module.nodes {
            match &node.cell {
                Cell::Mux { select, low, high } => {
                    for (bit, output) in node.outputs.iter().enumerate() {
                        let key = [select[bit], low[bit], high[bit]].map(|net| self.root(net));
                        let target = mux(key)
                            .unwrap_or_else(|| *muxes.entry(key).or_insert(Net::Signal(*output)));
                        changed |= self.alias(*output, target);
                    }
                }
                Cell::Demux { word, .. } if self.uniform(word).is_some() => {
                    for slot in node.outputs.chunks(word.len()) {
                        for output in &slot[1..] {
                            changed |= self.alias(*output, Net::Signal(slot[0]));
                        }
                    }
                }
                cell => {
                    if let Some(target) = self.flag(cell) {
                        changed |= self.alias(node.outputs[0], target);
                    }
                }
            }
        }
        changed
    }

    pub(crate) fn uniform(&self, bits: &[Net]) -> Option<Net> {
        let first = self.root(*bits.first()?);
        bits.iter()
            .all(|net| self.root(*net) == first)
            .then_some(first)
    }

    fn truth(&self, bits: &[Net]) -> Option<Net> {
        let mut roots = bits.iter().map(|net| self.root(*net));
        if roots.clone().any(|net| net == Net::HIGH) {
            return Some(Net::HIGH);
        }
        if roots.all(is_zero) {
            return Some(Net::LOW);
        }
        self.uniform(bits)
    }

    fn flag(&self, cell: &Cell) -> Option<Net> {
        match cell {
            Cell::Reduce {
                operator: Reduction::And | Reduction::Or,
                inverted: false,
                a,
            } => self.uniform(a),
            Cell::Connect { operator, a, b } => {
                let truths = [self.truth(a), self.truth(b)];
                let [absorbing, neutral] = match operator {
                    Connective::And => [Net::LOW, Net::HIGH],
                    Connective::Or => [Net::HIGH, Net::LOW],
                    Connective::Implies | Connective::Equivalent => return None,
                };
                match truths {
                    [Some(net), _] | [_, Some(net)] if net == absorbing => Some(absorbing),
                    [Some(net), other] | [other, Some(net)] if net == neutral => other,
                    _ => None,
                }
            }
            Cell::Compare { operator, a, b } => {
                let holds = self.always(*operator, a, b)?;
                Some(if holds { Net::HIGH } else { Net::LOW })
            }
            _ => None,
        }
    }

    fn always(&self, operator: Comparison, a: &[Net], b: &[Net]) -> Option<bool> {
        let (signed, [a, b], negated) = match operator {
            Comparison::Equal | Comparison::NotEqual => return None,
            Comparison::Less { signed } => (signed, [a, b], false),
            Comparison::GreaterEqual { signed } => (signed, [a, b], true),
            Comparison::Greater { signed } => (signed, [b, a], false),
            Comparison::LessEqual { signed } => (signed, [b, a], true),
        };
        let bound = |bits: &[Net], largest: bool| -> Vec<bool> {
            let sign = bits.len() - 1;
            bits.iter()
                .enumerate()
                .map(|(bit, net)| {
                    let flipped = signed && bit == sign;
                    match self.root(*net) {
                        Net::Signal(_) => largest,
                        net @ Net::Constant(_) => (net == Net::HIGH) != flipped,
                    }
                })
                .rev()
                .collect()
        };
        if bound(a, true) < bound(b, false) {
            return Some(!negated);
        }
        if bound(a, false) >= bound(b, true) {
            return Some(negated);
        }
        None
    }
}

/// An undefined bit reads as zero wherever no multiplexer replaces it.
pub(crate) fn is_zero(net: Net) -> bool {
    matches!(net, Net::Constant(Trit::Low | Trit::Undefined))
}

fn mux([select, low, high]: [Net; 3]) -> Option<Net> {
    match (select, low, high) {
        (Net::HIGH, _, high) => Some(high),
        (Net::Constant(_), low, _) => Some(low),
        (_, low, high) if low == high => Some(low),
        (_, Net::UNDEFINED, arm) | (_, arm, Net::UNDEFINED) => Some(arm),
        (select, Net::LOW, Net::HIGH) => Some(select),
        _ => None,
    }
}
