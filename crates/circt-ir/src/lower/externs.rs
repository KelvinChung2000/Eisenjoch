use std::collections::BTreeSet;
use std::fmt::Write;

use super::{joined, literal, Quoted};
use crate::netlist::ParameterValue;
use crate::view::HwModule;

#[derive(PartialEq, Eq)]
pub(super) struct Signature {
    pub(super) module: String,
    pub(super) inputs: Vec<(String, usize)>,
    pub(super) outputs: Vec<(String, usize)>,
    pub(super) parameters: Vec<(String, String)>,
}

#[derive(Default)]
pub(super) struct Externs {
    pub(super) text: String,
    symbols: Vec<(Signature, String)>,
    latches: BTreeSet<usize>,
}

impl Externs {
    pub(super) fn symbol(&mut self, signature: Signature) -> String {
        if let Some((_, symbol)) = self.symbols.iter().find(|(known, _)| *known == signature) {
            return symbol.clone();
        }
        let symbol = format!("{}.extern{}", signature.module, self.symbols.len());
        let ports = |ports: &[(String, usize)], direction: &str| -> Vec<String> {
            ports
                .iter()
                .enumerate()
                .map(|(index, (name, width))| match direction {
                    "in" => format!("in %p{index} {} : i{width}", Quoted(name)),
                    _ => format!("out {} : i{width}", Quoted(name)),
                })
                .collect()
        };
        let declared = [
            ports(&signature.inputs, "in"),
            ports(&signature.outputs, "out"),
        ];
        let parameters = parameter_list(
            signature
                .parameters
                .iter()
                .map(|(name, ty)| format!("{}: {ty}", Quoted(name))),
        );
        writeln!(
            self.text,
            "hw.module.extern @{}{parameters}({}) attributes {{verilogName = {}}}",
            Quoted(&symbol),
            joined(declared.concat()),
            Quoted(&signature.module),
        )
        .expect("a String takes any text");
        self.symbols.push((signature, symbol.clone()));
        symbol
    }

    pub(super) fn latch(&mut self, width: usize) -> String {
        let symbol = format!("{}{width}", HwModule::LATCH);
        if self.latches.insert(width) {
            let last = width - 1;
            let definition = format!(
                "module {symbol}(input en, input [{last}:0] d, output reg [{last}:0] q);\n  \
                 always_latch if (en) q = d;\n\
                 endmodule\n"
            );
            writeln!(
                self.text,
                "hw.module.extern @{symbol}(in %en \"en\" : i1, in %d \"d\" : i{width}, \
                 out \"q\" : i{width}) attributes {{{} = {}}}",
                HwModule::DEFINITION,
                Quoted(&definition),
            )
            .expect("a String takes any text");
        }
        symbol
    }
}

pub(super) fn parameter_list(parameters: impl Iterator<Item = String>) -> String {
    match joined(parameters) {
        list if list.is_empty() => list,
        list => format!("<{list}>"),
    }
}

pub(super) fn parameter_type(value: &ParameterValue) -> String {
    match value {
        ParameterValue::Integer(bits) => format!("i{}", bits.len()),
        ParameterValue::Text(_) => "none".to_owned(),
    }
}

pub(super) fn parameter_value(value: &ParameterValue) -> String {
    match value {
        ParameterValue::Integer(bits) => literal(bits.iter().copied()),
        ParameterValue::Text(text) => Quoted(text).to_string(),
    }
}
