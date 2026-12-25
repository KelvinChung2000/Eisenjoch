use std::fmt;

/// The level or the edge at which a pin acts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Polarity {
    Negative,
    Positive,
}

impl Polarity {
    const ALL: [Self; 2] = [Self::Positive, Self::Negative];

    pub(crate) fn is_positive(self) -> bool {
        self == Self::Positive
    }

    fn letter(self) -> char {
        match self {
            Self::Negative => 'N',
            Self::Positive => 'P',
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ResetRank {
    Asynchronous,
    /// Synchronous, whether the clock enable is active or not.
    AboveEnable,
    /// Synchronous, only while the clock enable is active.
    BelowEnable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ResetPin {
    pub(crate) rank: ResetRank,
    pub(crate) polarity: Polarity,
    pub(crate) value: bool,
}

/// A flip-flop or a latch of Yosys's internal cell library, which `simcells.v`
/// defines. Every one holds one bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RegisterType {
    FlipFlop {
        clock: Polarity,
        enable: Option<Polarity>,
        reset: Option<ResetPin>,
    },
    Latch {
        enable: Polarity,
        /// The level and the value of the asynchronous reset.
        reset: Option<(Polarity, bool)>,
    },
}

/// The pins that the types share by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RegisterPin {
    Clock,
    Data,
    Enable,
    Reset,
}

impl RegisterPin {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Clock => "C",
            Self::Data => "D",
            Self::Enable => "E",
            Self::Reset => "R",
        }
    }
}

impl RegisterType {
    pub(crate) const OUTPUT: &'static str = "Q";

    pub(crate) fn all() -> impl Iterator<Item = Self> {
        let optional = || [None].into_iter().chain(Polarity::ALL.map(Some));
        let flip_flops = Polarity::ALL.into_iter().flat_map(move |clock| {
            optional().flat_map(move |enable| {
                let resets = [None].into_iter().chain(reset_pins(enable).map(Some));
                resets.map(move |reset| Self::FlipFlop {
                    clock,
                    enable,
                    reset,
                })
            })
        });
        let latches = Polarity::ALL.into_iter().flat_map(|enable| {
            let resets = Polarity::ALL
                .into_iter()
                .flat_map(|polarity| [false, true].map(|value| Some((polarity, value))));
            let resets = [None].into_iter().chain(resets);
            resets.map(move |reset| Self::Latch { enable, reset })
        });
        flip_flops.chain(latches)
    }

    /// The level or the edge at which `pin` acts.
    pub(crate) fn polarity(self, pin: RegisterPin) -> Polarity {
        let polarity = match (self, pin) {
            (_, RegisterPin::Data) => Some(Polarity::Positive),
            (Self::FlipFlop { clock, .. }, RegisterPin::Clock) => Some(clock),
            (Self::FlipFlop { enable, .. }, RegisterPin::Enable) => enable,
            (Self::FlipFlop { reset, .. }, RegisterPin::Reset) => reset.map(|reset| reset.polarity),
            (Self::Latch { .. }, RegisterPin::Clock) => None,
            (Self::Latch { enable, .. }, RegisterPin::Enable) => Some(enable),
            (Self::Latch { reset, .. }, RegisterPin::Reset) => reset.map(|(polarity, _)| polarity),
        };
        polarity.unwrap_or_else(|| panic!("{self} has no pin {pin:?}. Ask for one of its pins."))
    }

    pub(crate) fn pins(self) -> Vec<RegisterPin> {
        let (is_clocked, has_enable, has_reset) = match self {
            Self::FlipFlop { enable, reset, .. } => (true, enable.is_some(), reset.is_some()),
            Self::Latch { reset, .. } => (false, true, reset.is_some()),
        };
        [
            (true, RegisterPin::Data),
            (is_clocked, RegisterPin::Clock),
            (has_enable, RegisterPin::Enable),
            (has_reset, RegisterPin::Reset),
        ]
        .into_iter()
        .filter_map(|(is_present, pin)| is_present.then_some(pin))
        .collect()
    }
}

fn reset_pins(enable: Option<Polarity>) -> impl Iterator<Item = ResetPin> {
    [
        ResetRank::Asynchronous,
        ResetRank::AboveEnable,
        ResetRank::BelowEnable,
    ]
    .into_iter()
    .filter(move |rank| enable.is_some() || *rank != ResetRank::BelowEnable)
    .flat_map(|rank| {
        Polarity::ALL.into_iter().flat_map(move |polarity| {
            [false, true].map(|value| ResetPin {
                rank,
                polarity,
                value,
            })
        })
    })
}

impl fmt::Display for RegisterType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let enable_suffix = |enable: Option<Polarity>| if enable.is_some() { "E" } else { "" };
        let letter = |polarity: Option<Polarity>| {
            polarity.map_or(String::new(), |polarity| polarity.letter().to_string())
        };
        match *self {
            Self::FlipFlop {
                clock,
                enable,
                reset,
            } => {
                let family = match reset.map(|reset| reset.rank) {
                    None | Some(ResetRank::Asynchronous) => "DFF",
                    Some(ResetRank::AboveEnable) => "SDFF",
                    Some(ResetRank::BelowEnable) => "SDFFC",
                };
                write!(
                    formatter,
                    "$_{family}{}_{}{}{}_",
                    enable_suffix(enable),
                    clock.letter(),
                    letter(reset.map(|reset| reset.polarity))
                        + reset.map_or("", |reset| if reset.value { "1" } else { "0" }),
                    letter(enable),
                )
            }
            Self::Latch { enable, reset } => write!(
                formatter,
                "$_DLATCH_{}{}{}_",
                enable.letter(),
                letter(reset.map(|(polarity, _)| polarity)),
                reset.map_or("", |(_, value)| if value { "1" } else { "0" }),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn every_type_has_its_own_yosys_name() {
        let names: HashSet<String> = RegisterType::all().map(|kind| kind.to_string()).collect();
        assert_eq!(names.len(), RegisterType::all().count());
        for name in [
            "$_DFF_P_",
            "$_DFFE_NP_",
            "$_DFF_PN1_",
            "$_DFFE_PP0N_",
            "$_SDFF_NP0_",
            "$_SDFFE_PN1P_",
            "$_SDFFCE_PP0P_",
            "$_DLATCH_N_",
            "$_DLATCH_PP1_",
        ] {
            assert!(names.contains(name), "{name}");
        }
    }
}
