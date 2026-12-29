use num_bigint::BigUint;

use super::nets::Net;
use super::operator::Key;
use crate::cell::Setting;
use crate::passes::techmap::elaboration::{literal, TEMPLATE_INSTANCE};
use crate::technology::constructions::Fact;
use crate::technology::template::Template;
use crate::technology::ModuleHeader;

/// The bits of a net in the parameters `NETS_*`, and the nets that they can tell apart.
const NET_BITS: usize = 16;
pub(super) const MAX_NETS: usize = (1 << (NET_BITS - 1)) - 1;
/// The input with a bit for each net.
const NETS: &str = "N";

/// A module `name` that instantiates a map file as the key says.
pub(super) fn stand_in(
    name: &str,
    key: &Key,
    operator: &ModuleHeader,
    template: &Template,
    number: impl Fn(&Fact) -> usize,
) -> String {
    let settings = key.operator.parameters.iter();
    let settings = settings.map(|(name, setting)| (name.as_str(), verilog(setting)));
    let facts = template.header.parameters.iter().filter_map(|name| {
        let value = match Fact::read(name, operator)? {
            Fact::Nets(port) => nets_of(key, &port),
            Fact::Needs(port) => {
                let mut outputs = key.outputs.iter();
                usize::from(outputs.any(|(name, _)| *name == port)).to_string()
            }
            fact @ (Fact::LutInputs | Fact::Chain(_)) => number(&fact).to_string(),
        };
        Some((name.as_str(), value))
    });
    let settings = settings.chain(facts);
    let settings: Vec<_> = settings
        .map(|(name, value)| format!(".{name}({value})"))
        .collect();
    let inputs = key.operator.inputs.iter();
    let inputs = inputs.map(|(port, nets)| format!(".{port}({})", concatenation(nets)));
    let outputs = key.outputs.iter();
    let ports = template.header.ports.iter().map(|port| &port.name);
    let ports = ports.filter(|port| key.operator.inputs.iter().all(|(input, _)| input != *port));
    let is_read = |port: &String| key.outputs.iter().any(|(output, _)| output == port);
    let connected = ports.map(|port| match is_read(port) {
        true => format!(".{port}({port})"),
        false => format!(".{port}()"),
    });
    let outputs = outputs.map(|(port, width)| format!("output [{}:0] {port}", width - 1));
    let nets = key.nets();
    let input = (nets > 0).then(|| format!("input [{}:0] {NETS}", nets - 1));
    format!(
        "(* keep_hierarchy *) module {name}({});\n  {} #({}) {TEMPLATE_INSTANCE}({});\nendmodule\n",
        input
            .into_iter()
            .chain(outputs)
            .collect::<Vec<_>>()
            .join(", "),
        template.symbol,
        settings.join(", "),
        inputs.chain(connected).collect::<Vec<_>>().join(", "),
    )
}

/// An integer of 32 bits stays signed, as in the map file of an operator that is inside another.
fn verilog(setting: &Setting) -> String {
    match setting {
        Setting::Integer(constant)
            if constant.width == 32 && constant.value() <= BigUint::from(i32::MAX as u32) =>
        {
            constant.value().to_string()
        }
        setting => literal(setting),
    }
}

fn nets_of(key: &Key, port: &str) -> String {
    let mut inputs = key.operator.inputs.iter();
    let input = inputs.find(|(name, _)| name == port);
    let (_, nets) = input.expect("an operator connects each of its inputs");
    let nets_from_the_top = nets.iter().rev();
    let number = nets_from_the_top.fold(BigUint::ZERO, |number, net| {
        (number << NET_BITS) + net.code()
    });
    format!("{}'h{number:x}", NET_BITS * nets.len())
}

/// The nets in parts, where each one is a constant word, a part of the input or its complement.
fn concatenation(nets: &[Net]) -> String {
    let runs = nets.chunk_by(|low, high| match low.is_constant() {
        true => high.is_constant(),
        false => high.code() == low.code() + 2,
    });
    let mut runs: Vec<_> = runs.map(run).collect();
    runs.reverse();
    format!("{{{}}}", runs.join(", "))
}

fn run(nets: &[Net]) -> String {
    let (first, last) = (nets[0], nets[nets.len() - 1]);
    if first.is_constant() {
        let digits = nets.iter().rev();
        let digits: String = digits.map(|net| net.code().to_string()).collect();
        return format!("{}'b{digits}", nets.len());
    }
    let complement = if first.is_inverted() { "~" } else { "" };
    format!(
        "{complement}{NETS}[{}:{}]",
        last.number() - 1,
        first.number() - 1
    )
}
