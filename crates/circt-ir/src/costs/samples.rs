use std::fmt::Write as _;

use crate::target::{Choice, Read};

/// The words of a sample with the least bits that show how the costs of a bitwise operator grow.
pub(super) const BITWISE_WIDTH: u32 = 8;

/// A small design whose costs are those of one operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Sample {
    Adder(u32),
    Subtractor(u32),
    AdderOfChoice(Choice, u32),
    /// Two adders after each other, which cannot become one.
    TwoAdders(u32),
    Mux(Choice),
    /// A choice between four values.
    Select,
    Comparison(u32),
    ComparisonWithConstant(u32),
    Register,
    Memory(Read, u64),
    Product(Form, Factors),
}

/// What surrounds the product of a multiplier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Form {
    Alone,
    Registered,
    /// Logic of the product with another word.
    BeforeLogic,
    /// A sum with that logic, which settles late.
    WithLateAddend,
    Sum {
        products: usize,
    },
}

/// The widths of the operands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Factors {
    pub(super) left: u32,
    pub(super) right: u32,
}

/// The ports and the body of an hw module.
#[derive(Default)]
struct Text {
    inputs: String,
    body: String,
    outputs: Vec<(String, u32)>,
}

impl Text {
    fn input(&mut self, name: &str, width: u32) {
        write!(self.inputs, "in %{name} : i{width}, ").expect("a String takes any text");
    }

    fn inputs(&mut self, names: &[&str], width: u32) {
        for name in names {
            self.input(name, width);
        }
    }

    fn clock(&mut self) {
        self.inputs += "in %clock : !seq.clock, ";
    }

    fn line(&mut self, line: &str) {
        self.body += line;
        self.body.push('\n');
    }

    fn output(&mut self, name: &str, width: u32) {
        self.outputs.push((name.to_owned(), width));
    }

    fn finished(self, name: &str) -> String {
        let outputs = self.outputs.iter();
        let ports: Vec<_> = outputs
            .map(|(name, width)| format!("out {name} : i{width}"))
            .collect();
        let values: Vec<_> = self
            .outputs
            .iter()
            .map(|(name, _)| format!("%{name}"))
            .collect();
        let types: Vec<_> = self
            .outputs
            .iter()
            .map(|(_, width)| format!("i{width}"))
            .collect();
        format!(
            "hw.module @{name}({}{}) {{\n{}hw.output {} : {}\n}}\n",
            self.inputs,
            ports.join(", "),
            self.body,
            values.join(", "),
            types.join(", ")
        )
    }

    /// The choice in front of `%chosen`.
    fn choice(&mut self, choice: Choice, width: u32) {
        self.inputs(&["b", "c"], width);
        self.input("s", 1);
        match choice {
            Choice::TwoValues => self.line(&format!("%chosen = comb.mux %s, %b, %c : i{width}")),
            Choice::Digit => {
                self.input("d", width);
                self.input("t", 1);
                self.line(&format!("%zero = hw.constant 0 : i{width}"));
                self.line(&format!("%low = comb.mux %s, %b, %zero : i{width}"));
                self.line(&format!("%high = comb.mux %s, %d, %c : i{width}"));
                self.line(&format!("%chosen = comb.mux %t, %high, %low : i{width}"));
            }
        }
    }

    /// The product `%name` of two new inputs, with all its bits. Returns its width.
    fn product(&mut self, name: &str, Factors { left, right }: Factors) -> u32 {
        let width = left + right;
        for (side, narrow, zeros) in [("left", left, right), ("right", right, left)] {
            self.input(&format!("{name}_{side}"), narrow);
            self.line(&format!("%{name}_{side}_zeros = hw.constant 0 : i{zeros}"));
            self.line(&format!(
                "%{name}_{side}_wide = comb.concat %{name}_{side}_zeros, %{name}_{side} : i{zeros}, i{narrow}"
            ));
        }
        self.line(&format!(
            "%{name} = comb.mul %{name}_left_wide, %{name}_right_wide : i{width}"
        ));
        width
    }
}

impl Sample {
    /// The hw module `name` with the sample.
    pub(super) fn text(self, name: &str) -> String {
        let mut text = Text::default();
        match self {
            Self::Adder(width) => {
                text.inputs(&["a", "b"], width);
                text.line(&format!("%y = comb.add %a, %b : i{width}"));
                text.output("y", width);
            }
            Self::Subtractor(width) => {
                text.inputs(&["a", "b"], width);
                text.line(&format!("%y = comb.sub %a, %b : i{width}"));
                text.output("y", width);
            }
            Self::AdderOfChoice(choice, width) => {
                text.input("a", width);
                text.choice(choice, width);
                text.line(&format!("%y = comb.add %a, %chosen : i{width}"));
                text.output("y", width);
            }
            Self::TwoAdders(width) => {
                text.inputs(&["a", "b", "c"], width);
                text.line(&format!("%x = comb.add %a, %b : i{width}"));
                text.line(&format!("%y = comb.add %x, %c : i{width}"));
                text.output("x", width);
                text.output("y", width);
            }
            Self::Mux(choice) => {
                text.choice(choice, BITWISE_WIDTH);
                text.output("chosen", BITWISE_WIDTH);
            }
            Self::Select => {
                let width = BITWISE_WIDTH;
                text.inputs(&["a", "b", "c", "d"], width);
                text.inputs(&["s", "t"], 1);
                text.line(&format!("%low = comb.mux %s, %b, %a : i{width}"));
                text.line(&format!("%high = comb.mux %s, %d, %c : i{width}"));
                text.line(&format!("%y = comb.mux %t, %high, %low : i{width}"));
                text.output("y", width);
            }
            Self::Comparison(width) => {
                text.inputs(&["a", "b"], width);
                text.line(&format!("%y = comb.icmp ult %a, %b : i{width}"));
                text.output("y", 1);
            }
            Self::ComparisonWithConstant(width) => {
                text.input("a", width);
                let digits = "10".repeat(width as usize / 2);
                let constant =
                    u128::from_str_radix(&digits, 2).expect("the text has binary digits");
                text.line(&format!("%limit = hw.constant {constant} : i{width}"));
                text.line(&format!("%y = comb.icmp ult %a, %limit : i{width}"));
                text.output("y", 1);
            }
            Self::Register => {
                text.clock();
                text.input("a", 1);
                text.line("%y = seq.firreg %a clock %clock : i1");
                text.output("y", 1);
            }
            Self::Memory(read, depth) => {
                let (width, address) = (BITWISE_WIDTH, depth.trailing_zeros());
                let latency = match read {
                    Read::AfterAddress => 0,
                    Read::AfterClock => 1,
                };
                let ty = format!("<{depth} x {width}>");
                text.clock();
                text.inputs(&["read", "write"], address);
                text.input("data", width);
                text.input("enable", 1);
                text.line(&format!(
                    "%memory = seq.firmem {latency}, 1, old, port_order : {ty}"
                ));
                text.line(&format!(
                    "%y = seq.firmem.read_port %memory[%read], clock %clock : {ty}"
                ));
                text.line(&format!(
                    "seq.firmem.write_port %memory[%write] = %data, clock %clock enable %enable : {ty}"
                ));
                text.output("y", width);
            }
            Self::Product(form, factors) => {
                let width = text.product("p", factors);
                match form {
                    Form::Alone => text.output("p", width),
                    Form::Registered => {
                        text.clock();
                        text.line(&format!("%y = seq.firreg %p clock %clock : i{width}"));
                        text.output("y", width);
                    }
                    Form::BeforeLogic => {
                        text.input("c", width);
                        text.line(&format!("%y = comb.xor %p, %c : i{width}"));
                        text.output("y", width);
                    }
                    Form::WithLateAddend => {
                        text.input("c", width);
                        text.product("q", factors);
                        text.line(&format!("%late = comb.xor %p, %c : i{width}"));
                        text.line(&format!("%y = comb.add %q, %late : i{width}"));
                        text.output("y", width);
                    }
                    Form::Sum { products } => {
                        let others = (1..products).map(|index| {
                            let name = format!("p{index}");
                            text.product(&name, factors);
                            format!(", %{name}")
                        });
                        let others: String = others.collect();
                        text.line(&format!("%y = comb.add %p{others} : i{width}"));
                        text.output("y", width);
                    }
                }
            }
        }
        text.finished(name)
    }
}
