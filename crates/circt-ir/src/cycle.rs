use crate::fold::Roots;
use crate::netlist::{Cell, Driver, Net, NetlistModule, Signal};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visit {
    New,
    Open,
    Done,
}

/// The signals at which a combinational path closes on itself. Registers,
/// memory writes and instances end a path.
pub(crate) fn combinational_cycles(module: &NetlistModule, roots: &Roots) -> Vec<Signal> {
    let mut visits = vec![Visit::New; module.drivers.len()];
    let mut closing = Vec::new();
    for index in 0..module.drivers.len() {
        let mut stack = vec![(Signal(index as u32), None::<Vec<Signal>>)];
        while let Some((signal, pending)) = stack.last_mut() {
            let signal = *signal;
            let visit = &mut visits[signal.0 as usize];
            let pending = match pending {
                Some(pending) => pending,
                None if *visit == Visit::New => {
                    *visit = Visit::Open;
                    pending.insert(dependencies(module, roots, signal))
                }
                None => {
                    if *visit == Visit::Open {
                        closing.push(signal);
                    }
                    stack.pop();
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

fn dependencies(module: &NetlistModule, roots: &Roots, signal: Signal) -> Vec<Signal> {
    let Driver::Node { node, bit } = module.driver(signal) else {
        return Vec::new();
    };
    let outputs = &module.nodes[node].outputs;
    let nets: Vec<Net> = match &module.nodes[node].cell {
        Cell::FlipFlop(_) => Vec::new(),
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
