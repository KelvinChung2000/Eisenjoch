use crate::ffi::Api;
use crate::view::OpKind;
use crate::wiring::Bit;

/// The condition that a net has the level `active`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Literal<'m> {
    pub(super) bit: Bit<'m>,
    pub(super) active: bool,
}

impl<'m> Literal<'m> {
    /// Looks through the inverters in front of `bit`.
    pub(super) fn of(api: &'static Api, mut bit: Bit<'m>, mut active: bool) -> Self {
        while let Bit::Signal { value, index } = bit {
            let Some(operation) = value.defining_operation(api) else {
                break;
            };
            bit = match (OpKind::read(operation), operation.operands().as_slice()) {
                (Some(OpKind::ClockInverter), &[clock]) => {
                    active = !active;
                    Bit::of(api, clock, 0)
                }
                (Some(OpKind::Xor), &[left, right]) => {
                    let [left, right] = [left, right].map(|side| Bit::of(api, side, index));
                    let (inverted, other) = match (left, right) {
                        (Bit::Constant(inverted), other) | (other, Bit::Constant(inverted)) => {
                            (inverted, other)
                        }
                        _ => break,
                    };
                    active ^= inverted;
                    other
                }
                _ => break,
            };
        }
        Self { bit, active }
    }

    pub(super) fn negated(self) -> Self {
        Self {
            active: !self.active,
            ..self
        }
    }
}

/// What the pins of a flip-flop do to one bit. The reset outranks the enable.
pub(super) struct Pins<'m> {
    /// The value of the reset, and the products of literals that each activate it.
    pub(super) reset: Option<(bool, Vec<Vec<Literal<'m>>>)>,
    /// The bit loads `data` if all of the literals hold.
    pub(super) enable: Vec<Literal<'m>>,
    pub(super) data: Bit<'m>,
}

impl Default for Pins<'_> {
    fn default() -> Self {
        Self {
            reset: None,
            enable: Vec::new(),
            data: Bit::Constant(false),
        }
    }
}

impl<'m> Pins<'m> {
    /// Takes in the muxes in front of `next`, the outermost one first. A constant
    /// that an outer mux can hold back resets the bit only while it is enabled.
    pub(super) fn absorb(
        &mut self,
        api: &'static Api,
        next: Bit<'m>,
        held: Bit<'m>,
        can_reset: bool,
    ) {
        self.data = next;
        loop {
            if self.data == held {
                self.data = Bit::Constant(false);
                self.enable = vec![Literal {
                    bit: Bit::Constant(false),
                    active: true,
                }];
                return;
            }
            let Some((select, [high, low])) = mux(api, self.data) else {
                return;
            };
            if high == low {
                self.data = high;
                continue;
            }
            if let Bit::Constant(constant) = select.bit {
                self.data = if constant == select.active { high } else { low };
                continue;
            }
            if high.constant().is_some() && low.constant().is_some() {
                return;
            }
            let arms = [(select, high, low), (select.negated(), low, high)];
            let resets_to = |bit: Bit<'_>| {
                let value = bit.constant().filter(|_| can_reset)?;
                let known = self.reset.as_ref().map(|(known, _)| *known);
                (known.unwrap_or(value) == value).then_some(value)
            };
            let reset = arms
                .iter()
                .find_map(|(when, arm, other)| Some((*when, resets_to(*arm)?, *other)));
            if let Some((when, value, other)) = reset {
                let products = &mut self.reset.get_or_insert((value, Vec::new())).1;
                products.push([self.enable.as_slice(), &[when]].concat());
                self.data = other;
                continue;
            }
            let Some((when, _, other)) = arms.into_iter().find(|(_, arm, _)| *arm == held) else {
                return;
            };
            self.enable.push(when.negated());
            self.data = other;
        }
    }
}

/// The select of the mux that makes `bit`, and the arms for a high and a low select.
fn mux<'m>(api: &'static Api, bit: Bit<'m>) -> Option<(Literal<'m>, [Bit<'m>; 2])> {
    let Bit::Signal { value, index } = bit else {
        return None;
    };
    let operation = value.defining_operation(api)?;
    if OpKind::read(operation)? != OpKind::Mux {
        return None;
    }
    let &[select, high, low] = operation.operands().as_slice() else {
        unreachable!("a verified mux has three operands")
    };
    let select = Literal::of(api, Bit::of(api, select, 0), true);
    Some((select, [high, low].map(|arm| Bit::of(api, arm, index))))
}
