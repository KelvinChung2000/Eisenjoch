use std::collections::BTreeSet;
use std::fmt::Write;

use super::{joined, literal, Quoted};
use crate::cell::{latch_declaration, latch_symbol};
use crate::netlist::ParameterValue;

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
    latches: BTreeSet<u32>,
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

    pub(super) fn latch(&mut self, width: u32) -> String {
        if self.latches.insert(width) {
            writeln!(self.text, "{}", latch_declaration(width)).expect("a String takes any text");
        }
        latch_symbol(width)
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
