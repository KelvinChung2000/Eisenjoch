use std::fmt;

use crate::register_type::{Polarity, RegisterType, ResetPin, ResetRank};
use crate::technology::LegalRegister;

/// What one bit needs from its cell. A polarity is the one that needs no inverter.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Demand {
    FlipFlop {
        clock: Polarity,
        enable: Option<Polarity>,
        reset: Option<ResetDemand>,
        starts_high: bool,
    },
    Latch {
        enable: Polarity,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ResetDemand {
    pub(super) is_asynchronous: bool,
    pub(super) polarity: Polarity,
    pub(super) value: bool,
}

impl fmt::Display for Demand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::FlipFlop {
                reset, starts_high, ..
            } => {
                formatter.write_str("a flip-flop with ")?;
                if let Some(reset) = reset {
                    let kind = match reset.is_asynchronous {
                        true => "an asynchronous",
                        false => "a synchronous",
                    };
                    write!(formatter, "{kind} reset to {} and ", u8::from(reset.value))?;
                }
                write!(formatter, "the initial value {}", u8::from(starts_high))
            }
            Self::Latch { .. } => formatter.write_str("a latch"),
        }
    }
}

/// A type of the technology, and what the logic around the cell adds to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Plan {
    pub(super) kind: RegisterType,
    /// The cell holds the complement of the bit.
    pub(super) is_inverted: bool,
    /// A mux in front of the data reloads the bit while the enable is inactive.
    pub(super) holds_in_logic: bool,
    /// A gate in front of the data loads the value of the synchronous reset.
    pub(super) resets_in_logic: bool,
}

/// The logic that a plan adds, the most expensive kind first.
type Cost = (bool, bool, bool, u32, u32);

impl Plan {
    /// The cheapest plan, or `None` if no type of the technology can meet the demand.
    pub(super) fn of(legal: &[LegalRegister], demand: Demand) -> Option<Self> {
        let plans = legal.iter().flat_map(|register| {
            let plans = [false, true].map(|is_inverted| plan(register, demand, is_inverted));
            plans.into_iter().flatten()
        });
        let best = plans.min_by_key(|(plan, cost)| (*cost, plan.kind.to_string()));
        best.map(|(plan, _)| plan)
    }
}

fn plan(register: &LegalRegister, demand: Demand, is_inverted: bool) -> Option<(Plan, Cost)> {
    let differs = |wanted: Polarity, pin: Polarity| u32::from(wanted != pin);
    match (demand, register.kind) {
        (
            Demand::FlipFlop {
                clock,
                enable,
                reset,
                starts_high,
            },
            RegisterType::FlipFlop {
                clock: clock_pin,
                enable: enable_pin,
                reset: reset_pin,
            },
        ) => {
            let starts_right = match starts_high != is_inverted {
                true => register.starts_high,
                false => register.starts_low,
            };
            if !starts_right {
                return None;
            }
            let resets_in_logic = match (reset, reset_pin) {
                (Some(reset), Some(pin)) if meets(reset, pin, is_inverted) => false,
                (Some(reset), _) if reset.is_asynchronous => return None,
                (Some(_), _) => true,
                (None, _) => false,
            };
            let holds_in_logic = enable.is_some() && enable_pin.is_none();
            let is_reset_used = reset.is_some() && !resets_in_logic;
            let unused = match reset_pin {
                Some(pin) if !is_reset_used => match pin.rank {
                    ResetRank::Asynchronous => 4,
                    _ => 2 + u32::from(pin.value),
                },
                _ => 0,
            } + u32::from(enable.is_none() && enable_pin.is_some());
            let inverters = differs(clock, clock_pin)
                + match (enable, enable_pin) {
                    (Some(wanted), Some(pin)) => differs(wanted, pin),
                    _ => 0,
                }
                + match (reset, reset_pin) {
                    (Some(reset), Some(pin)) if is_reset_used => {
                        differs(reset.polarity, pin.polarity)
                    }
                    _ => 0,
                };
            let plan = Plan {
                kind: register.kind,
                is_inverted,
                holds_in_logic,
                resets_in_logic,
            };
            let cost = (
                is_inverted,
                resets_in_logic,
                holds_in_logic,
                inverters,
                unused,
            );
            Some((plan, cost))
        }
        (
            Demand::Latch { enable },
            RegisterType::Latch {
                enable: enable_pin,
                reset,
            },
        ) if !is_inverted => {
            let plan = Plan {
                kind: register.kind,
                is_inverted,
                holds_in_logic: false,
                resets_in_logic: false,
            };
            let unused = reset.map_or(0, |(_, value)| 1 + u32::from(value));
            let inverters = differs(enable, enable_pin);
            Some((plan, (false, false, false, inverters, unused)))
        }
        _ => None,
    }
}

fn meets(reset: ResetDemand, pin: ResetPin, is_inverted: bool) -> bool {
    reset.is_asynchronous == (pin.rank == ResetRank::Asynchronous)
        && pin.value == (reset.value != is_inverted)
}
