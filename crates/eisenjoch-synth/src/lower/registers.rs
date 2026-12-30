use super::externs::Externs;
use super::{joined, literal, ModuleLowering, Quoted, Value};
use crate::netlist::{AsyncLoad, Bits, Cell, Control, Driver, FlipFlop, Net, Node};

struct SynchronousReset {
    control: Control,
    value: Bits,
    otherwise: Bits,
}

impl ModuleLowering<'_> {
    pub(super) fn lower_flip_flop(&mut self, result: Value, node: &Node, flip_flop: &FlipFlop) {
        let width = node.outputs.len();
        let ty = format!("i{width}");
        let clock = self.clock(flip_flop.clock);
        let clear = match (&flip_flop.load, flip_flop.enable) {
            (None, None) => self.synchronous_reset(&flip_flop.next),
            _ => None,
        };
        let mut next = match &clear {
            Some(clear) => self.word(&clear.otherwise),
            None => self.word(&flip_flop.next),
        };
        if let Some(enable) = flip_flop.enable {
            let enable = self.asserted(enable);
            next = self.mux(enable, next, result, &ty);
        }
        let reset = match (&flip_flop.load, &clear) {
            (Some(AsyncLoad { control, value }), _) => Some(("async", control, value)),
            (None, Some(clear)) => Some(("sync", &clear.control, &clear.value)),
            (None, None) => None,
        };
        let reset = reset.map(|(kind, control, value)| {
            let control = self.asserted(*control);
            let value = self.word(value);
            format!(" reset {kind} {control}, {value}")
        });
        let states: Vec<Option<bool>> = node
            .outputs
            .iter()
            .map(|output| self.module.power_on.get(output).copied())
            .collect();
        let preset = states.iter().any(Option::is_some).then(|| {
            let bits = states.iter().map(|state| state.unwrap_or(false));
            format!(" preset {}", literal(bits))
        });
        let name = Quoted(&flip_flop.name);
        self.define(
            result,
            format_args!(
                "seq.firreg {next} clock {clock}{}{} {{name = {name}}} : {ty}",
                reset.unwrap_or_default(),
                preset.unwrap_or_default(),
            ),
        );
    }

    pub(super) fn lower_latch(
        &mut self,
        result: Value,
        name: &str,
        [enable, data]: [&[Net]; 2],
        externs: &mut Externs,
    ) {
        let mut groups: Vec<(Net, Bits)> = Vec::new();
        for (enable, data) in enable.iter().zip(data) {
            let enable = self.roots.root(*enable);
            match groups.last_mut() {
                Some((last, word)) if *last == enable => word.push(*data),
                _ => groups.push((enable, vec![*data])),
            }
        }
        let whole = groups.len() == 1;
        let mut parts = Vec::new();
        for (enable, data) in groups {
            let width = data.len();
            let [enable, data] = [self.word(&[enable]), self.word(&data)];
            let latch = externs.latch(width as u32);
            let op = format!(
                "hw.instance {} @{latch}(en: {enable}: i1, d: {data}: i{width}) -> (q: i{width})",
                Quoted(name)
            );
            match whole {
                true => self.define(result, format_args!("{op}")),
                false => parts.push((self.emit(format_args!("{op}")), format!("i{width}"))),
            }
        }
        if !whole {
            let values = joined(parts.iter().rev().map(|(value, _)| value));
            let types = joined(parts.iter().rev().map(|(_, ty)| ty));
            self.define(result, format_args!("comb.concat {values} : {types}"));
        }
    }

    /// The outermost choice of `next`, if one arm of it is constant in every bit.
    fn synchronous_reset(&self, next: &[Net]) -> Option<SynchronousReset> {
        let mut select = None;
        let mut arms = [Vec::new(), Vec::new()];
        for net in next.iter().map(|net| self.roots.root(*net)) {
            let choice = match net {
                Net::Constant(_) => [net, net],
                Net::Signal(signal) => {
                    let Driver::Node { node, bit } = self.module.driver(signal) else {
                        return None;
                    };
                    let Cell::Mux {
                        select: selects,
                        low,
                        high,
                    } = &self.module.nodes[node].cell
                    else {
                        return None;
                    };
                    let chosen = self.roots.root(selects[bit]);
                    if *select.get_or_insert(chosen) != chosen {
                        return None;
                    }
                    [low[bit], high[bit]]
                }
            };
            for (arm, net) in arms.iter_mut().zip(choice) {
                arm.push(net);
            }
        }
        let net = select?;
        let [low, high] = arms;
        let (active_high, value, otherwise) = if self.is_constant(&high) {
            (true, high, low)
        } else if self.is_constant(&low) {
            (false, low, high)
        } else {
            return None;
        };
        Some(SynchronousReset {
            control: Control { net, active_high },
            value,
            otherwise,
        })
    }

    fn is_constant(&self, bits: &[Net]) -> bool {
        bits.iter()
            .all(|net| matches!(self.roots.root(*net), Net::Constant(_)))
    }
}
