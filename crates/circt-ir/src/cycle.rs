use std::collections::HashMap;

use crate::fold::Roots;
use crate::netlist::{Cell, Driver, Net, NetlistModule, Signal};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    New,
    Open,
    Done,
}

/// The signals on each combinational path that closes on itself. Registers, memory
/// writes and instances end a path. A path runs through the latches that one
/// enable opens together.
pub(crate) fn combinational_cycles(module: &NetlistModule, roots: &Roots) -> Vec<Signal> {
    let mut latches: HashMap<Net, Vec<Signal>> = HashMap::new();
    for node in &module.nodes {
        if let Cell::Latch { enable, .. } = &node.cell {
            for (enable, output) in enable.iter().zip(&node.outputs) {
                let together = latches.entry(roots.root(*enable)).or_default();
                together.push(*output);
            }
        }
    }
    let every = (0..module.drivers.len() as u32).map(Signal);
    let mut cycles = cycles_through(module, roots, None, every);
    for (enable, outputs) in latches {
        cycles.extend(cycles_through(module, roots, Some(enable), outputs));
    }
    cycles
}

fn cycles_through(
    module: &NetlistModule,
    roots: &Roots,
    open: Option<Net>,
    starts: impl IntoIterator<Item = Signal>,
) -> Vec<Signal> {
    let mut visits = vec![Visit::New; module.drivers.len()];
    let mut closing = Vec::new();
    for start in starts {
        let mut stack = vec![(start, None::<Vec<Signal>>)];
        while let Some((signal, pending)) = stack.last_mut() {
            let signal = *signal;
            let visit = &mut visits[signal.0 as usize];
            let pending = match pending {
                Some(pending) => pending,
                None if *visit == Visit::New => {
                    *visit = Visit::Open;
                    pending.insert(dependencies(module, roots, open, signal))
                }
                None => {
                    let closes = *visit == Visit::Open;
                    stack.pop();
                    if closes {
                        let path = stack.iter().rev().map(|(signal, _)| *signal);
                        let after = path.take_while(|on_path| *on_path != signal);
                        closing.extend(after.chain([signal]));
                    }
                    continue;
                }
            };
            match pending.pop() {
                Some(next) => stack.push((next, None)),
                None => {
                    *visit = Visit::Done;
                    stack.pop();
                }
            }
        }
    }
    closing
}

fn dependencies(
    module: &NetlistModule,
    roots: &Roots,
    open: Option<Net>,
    signal: Signal,
) -> Vec<Signal> {
    let Driver::Node { node, bit } = module.driver(signal) else {
        return Vec::new();
    };
    let outputs = &module.nodes[node].outputs;
    let nets: Vec<Net> = match &module.nodes[node].cell {
        Cell::Latch { enable, data, .. } if open == Some(roots.root(enable[bit])) => {
            vec![data[bit]]
        }
        Cell::FlipFlop(_) | Cell::Latch { .. } => Vec::new(),
        Cell::Not { a } => vec![a[bit]],
        Cell::Mux { select, low, high } => vec![select[bit], low[bit], high[bit]],
        Cell::Word { operator, a, b } if operator.is_bitwise() => vec![a[bit], b[bit]],
        Cell::Word { a, b, .. } => {
            let carry = bit.checked_sub(1).map(|below| Net::Signal(outputs[below]));
            [a[bit], b[bit]].into_iter().chain(carry).collect()
        }
        _ if bit > 0 => vec![Net::Signal(outputs[0])],
        cell => cell.operands(),
    };
    nets.into_iter()
        .filter_map(|net| match roots.root(net) {
            Net::Signal(signal) => Some(signal),
            Net::Constant(_) => None,
        })
        .collect()
}
