use std::fmt;

/// Marks the pin of a pad cell that connects to the outside.
pub(crate) const EXTERNAL_PIN: &str = "iopad_external_pin";
/// Marks an input that wants a clock from a clock buffer.
pub(crate) const CLOCK_SINK: &str = "clkbuf_sink";
/// Marks an output that supplies a buffered clock.
pub(crate) const CLOCK_DRIVER: &str = "clkbuf_driver";

/// The parameters of a `$lut`: the number of its inputs, and its output for each value of
/// them.
pub(crate) const WIDTH: &str = "WIDTH";
pub(crate) const TABLE: &str = "LUT";

/// A generic cell that a pass writes by its name, so that its interface is fixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KnownCell {
    Lut,
    InputPad,
    OutputPad,
    ClockBuffer,
}

impl KnownCell {
    const ALL: [Self; 4] = [
        Self::Lut,
        Self::InputPad,
        Self::OutputPad,
        Self::ClockBuffer,
    ];

    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|cell| cell.name() == name)
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Lut => "$lut",
            Self::InputPad => "$input_pad",
            Self::OutputPad => "$output_pad",
            Self::ClockBuffer => "$clock_buffer",
        }
    }

    /// The key in `[cells]`.
    pub(super) fn entry(self) -> &'static str {
        &self.name()[1..]
    }

    pub(crate) fn input(self) -> &'static str {
        match self {
            Self::Lut => "A",
            Self::InputPad | Self::OutputPad | Self::ClockBuffer => "I",
        }
    }

    pub(crate) fn output(self) -> &'static str {
        match self {
            Self::Lut => "Y",
            Self::InputPad | Self::OutputPad | Self::ClockBuffer => "O",
        }
    }

    pub(crate) fn parameters(self) -> &'static [&'static str] {
        match self {
            Self::Lut => &[WIDTH, TABLE],
            Self::InputPad | Self::OutputPad | Self::ClockBuffer => &[],
        }
    }

    /// Whether a port of the cell has an attribute that the cell file gives to real cells.
    pub(super) fn marks(self, port: &str, attribute: &str) -> bool {
        let marked = match self {
            Self::Lut => return false,
            Self::InputPad => (self.input(), EXTERNAL_PIN),
            Self::OutputPad => (self.output(), EXTERNAL_PIN),
            Self::ClockBuffer => (self.output(), CLOCK_DRIVER),
        };
        marked == (port, attribute)
    }
}

/// The header that the module of the cell must have, in Verilog.
impl fmt::Display for KnownCell {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, input, output) = (self.name(), self.input(), self.output());
        match self {
            Self::Lut => write!(
                formatter,
                "module \\{name} #(parameter {WIDTH}, {TABLE}) (input [{WIDTH}-1:0] {input}, output {output})"
            ),
            Self::InputPad | Self::OutputPad | Self::ClockBuffer => {
                write!(formatter, "module \\{name} (input {input}, output {output})")
            }
        }
    }
}
