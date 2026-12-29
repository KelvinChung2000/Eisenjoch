use std::fmt::{self, Write as _};

use crate::context::Context;
use crate::description::Trigger;
use crate::passes::match_cells::{Pattern, PrototypeBit, Template};

/// What one bit needs from its cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::passes) struct Demand {
    pub(in crate::passes) trigger: Trigger,
    pub(in crate::passes) is_clock_inverted: bool,
    pub(in crate::passes) has_enable: bool,
    /// The reset outranks the enable.
    pub(in crate::passes) reset: Option<ResetDemand>,
    pub(in crate::passes) start: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::passes) struct ResetDemand {
    pub(in crate::passes) is_asynchronous: bool,
    pub(in crate::passes) value: bool,
}

const fn input(input: usize) -> PrototypeBit {
    PrototypeBit { input, index: 0 }
}

/// The inputs of the prototype, which are high while they act.
pub(super) const CLOCK: PrototypeBit = input(0);
pub(super) const DATA: PrototypeBit = input(1);
pub(super) const ENABLE: PrototypeBit = input(2);
pub(super) const RESET: PrototypeBit = input(3);

/// What logic does for a cell that lacks it. The most expensive kind comes first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag adds its own logic to the cell, and a cell can need several"
)]
pub(in crate::passes) struct Logic {
    /// The cell holds the complement of the bit.
    pub(in crate::passes) inverts: bool,
    /// A gate in front of the data loads the value of the synchronous reset.
    pub(in crate::passes) resets: bool,
    /// A mux in front of the data reloads the bit while the enable is inactive.
    pub(in crate::passes) holds: bool,
    pub(in crate::passes) inverts_clock: bool,
}

/// A cell of the technology, and what the logic around it adds.
#[derive(Clone, Debug)]
pub(in crate::passes) struct Plan {
    pub(in crate::passes) cell: Template,
    pub(in crate::passes) logic: Logic,
}

impl Plan {
    /// The plan with the least logic, or `None` if no cell can meet the demand.
    pub(in crate::passes) fn of(
        context: &Context<'_>,
        patterns: &[Pattern<'_>],
        demand: Demand,
    ) -> Option<Self> {
        demand.logic().find_map(|logic| {
            let text = demand.beside(logic).prototype();
            let cell = Template::find(context, patterns, &text)?;
            Some(Self { cell, logic })
        })
    }
}

impl Demand {
    /// The kinds of logic that can help, the cheapest one first.
    fn logic(self) -> impl Iterator<Item = Logic> {
        let choices = (0_u32..16).map(|choice| Logic {
            inverts: choice & 8 != 0,
            resets: choice & 4 != 0,
            holds: choice & 2 != 0,
            inverts_clock: choice & 1 != 0,
        });
        let can_reset = self.reset.is_some_and(|reset| !reset.is_asynchronous);
        choices.filter(move |logic| {
            (can_reset || !logic.resets)
                && (self.has_enable || !logic.holds)
                && (self.trigger == Trigger::Edge || !logic.inverts)
        })
    }

    /// What the cell has to do beside the logic.
    fn beside(self, logic: Logic) -> Self {
        let reset = self.reset.filter(|_| !logic.resets);
        Self {
            trigger: self.trigger,
            is_clock_inverted: self.is_clock_inverted != logic.inverts_clock,
            has_enable: self.has_enable && !logic.holds,
            reset: reset.map(|reset| ResetDemand {
                value: reset.value != logic.inverts,
                ..reset
            }),
            start: self.start.map(|start| start != logic.inverts),
        }
    }

    fn prototype(self) -> String {
        let clock = match (self.is_clock_inverted, self.trigger) {
            (true, _) => "%inverted",
            (false, Trigger::Level) => "%clock",
            (false, Trigger::Edge) => "%edge",
        };
        let mut body = String::new();
        let storage = match self.trigger {
            Trigger::Level => {
                body += "%high = hw.constant true\n%inverted = comb.xor %clock, %high : i1\n";
                format!("%q = hw.instance \"q\" @eisenjoch_latch1(en: {clock}: i1, d: %data: i1) -> (q: i1)")
            }
            Trigger::Edge => {
                body += "%edge = seq.to_clock %clock\n%inverted = seq.clock_inv %edge\n";
                let mut next = "%data";
                if self.has_enable {
                    body += "%loaded = comb.mux %enable, %data, %q : i1\n";
                    next = "%loaded";
                }
                let mut reset = String::new();
                if let Some(ResetDemand {
                    is_asynchronous,
                    value,
                }) = self.reset
                {
                    writeln!(body, "%level = hw.constant {value}")
                        .expect("a String takes any text");
                    if is_asynchronous {
                        reset += " reset async %reset, %level";
                    } else {
                        writeln!(body, "%next = comb.mux %reset, %level, {next} : i1")
                            .expect("a String takes any text");
                        next = "%next";
                    }
                }
                let start = self
                    .start
                    .map_or_else(String::new, |start| format!(" preset {}", u8::from(start)));
                format!("%q = seq.firreg {next} clock {clock}{reset}{start} : i1")
            }
        };
        format!(
            "hw.module.extern @eisenjoch_latch1(in %en : i1, in %d : i1, out q : i1)
            hw.module @prototype(in %clock : i1, in %data : i1, in %enable : i1, in %reset : i1, out q : i1) {{
            {body}{storage}
            hw.output %q : i1
            }}"
        )
    }
}

impl fmt::Display for Demand {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.trigger == Trigger::Level {
            return formatter.write_str("a latch");
        }
        let reset = self.reset.map(|reset| {
            let kind = match reset.is_asynchronous {
                true => "an asynchronous",
                false => "a synchronous",
            };
            format!("{kind} reset to {}", u8::from(reset.value))
        });
        let start = self
            .start
            .map(|start| format!("the initial value {}", u8::from(start)));
        let properties: Vec<_> = reset.into_iter().chain(start).collect();
        match properties.is_empty() {
            true => formatter.write_str("a flip-flop"),
            false => write!(formatter, "a flip-flop with {}", properties.join(" and ")),
        }
    }
}
