use std::ops::Add;

use crate::accumulation::absorbed_adders;
use crate::ffi::Api;
use crate::known_bits::{constant, extent};
use crate::operation::{Operation, Value};
use crate::product::{Factor, Product};
use crate::target::{Blocks, DspId, Read, Resources, Sites, TargetCosts};
use crate::view::{HwModule, OpKind, Type};
use crate::word::Word;

/// The resources of a module without the bodies of its instances, where each
/// multiplication that can use DSPs does so.
pub(crate) fn resources(costs: &dyn TargetCosts, module: HwModule<'_>) -> Resources {
    let (products, multipliers): (Vec<_>, Vec<_>) = module
        .operation()
        .body()
        .filter(|operation| OpKind::read(*operation) == Some(OpKind::Mul))
        .map(|operation| {
            let (multiplier, only_cell) = multiplier(costs, operation);
            ((operation, only_cell), multiplier)
        })
        .unzip();
    let absorbed = absorbed_adders(costs, &products).into_iter().sum();
    let logic = Resources {
        sites: logic_sites(costs, module).saturating_sub(absorbed),
        ..Resources::default()
    };
    logic + multipliers.into_iter().sum()
}

/// The blocks of the multiplications of a module that can use DSPs.
pub(crate) fn blocks_of_products(costs: &dyn TargetCosts, module: HwModule<'_>) -> Blocks {
    let products = module.operation().body();
    let products = products.filter(|operation| OpKind::read(*operation) == Some(OpKind::Mul));
    let blocks = products.map(|operation| multiplier(costs, operation).0.blocks);
    blocks.fold(Blocks::NONE, Add::add)
}

/// The LUT sites of everything but the multiplications.
pub(crate) fn logic_sites(costs: &dyn TargetCosts, module: HwModule<'_>) -> Sites {
    module
        .operation()
        .body()
        .filter_map(|operation| Some(logic(costs, operation, &OpKind::read(operation)?)))
        .sum()
}

/// The resources of a multiplication, and its cell if one computes all of it.
fn multiplier(costs: &dyn TargetCosts, operation: Operation<'_>) -> (Resources, Option<DspId>) {
    let api = operation.api;
    let operands = operation.operands();
    let width = operands[0].width(api);
    let mut partial = extent(api, operands[0]);
    let mut total = Resources::default();
    let mut only_cell = None;
    for operand in &operands[1..] {
        let Some(factor) = Factor::of(api, Word::whole(api, *operand)) else {
            return (Resources::default(), None);
        };
        let product = Product::new(partial, factor, width);
        let in_dsps = product.in_dsps(costs);
        only_cell = in_dsps
            .and_then(|multiplier| multiplier.only_cell)
            .filter(|_| total.blocks == Blocks::NONE);
        let cost = in_dsps.map(|multiplier| multiplier.cost);
        let cost = cost.unwrap_or_else(|| product.in_luts(costs));
        total = total + cost.resources();
        partial = product.extent();
    }
    (total, only_cell)
}

fn logic(costs: &dyn TargetCosts, operation: Operation<'_>, kind: &OpKind<'_>) -> Sites {
    let api = operation.api;
    let operands = operation.operands();
    let is_constant = |value: &Value<'_>| constant(api, *value).is_some();
    let variables = operands.iter().filter(|value| !is_constant(value)).count() as u64;
    let widths = operands.iter().map(|value| bits(api, *value));
    let widest = widths.max().unwrap_or(0);
    let result = || bits(api, operation.results()[0]);
    match kind {
        OpKind::Add => costs.adder(result()).sites * (operands.len() as u64 - 1),
        OpKind::Sub => costs.subtractor(result()).sites,
        OpKind::ICmp(_) if variables < 2 => costs.comparison_with_constant(widest).sites,
        OpKind::ICmp(_) => costs.comparison(widest).sites,
        OpKind::Mux if register_absorbs(operation) => Sites(0),
        OpKind::Mux => costs.choices(result(), 1),
        OpKind::ArrayGet => costs.choices(result(), choices(api, operands[0]) - 1),
        OpKind::And | OpKind::Or | OpKind::Xor => {
            costs.gates(result(), variables.saturating_sub(1))
        }
        OpKind::Parity => costs.gates(1, widest.into()),
        OpKind::Shl | OpKind::ShrU | OpKind::ShrS if !is_constant(&operands[1]) => {
            let stages = result().next_power_of_two().trailing_zeros();
            costs.choices(result(), stages.into())
        }
        OpKind::DivU | OpKind::DivS | OpKind::ModU | OpKind::ModS => {
            costs.subtractor(result()).sites * u64::from(result())
        }
        OpKind::Memory(memory) => {
            let read = Read::with_latency(memory.read_latency);
            costs.memory(memory.depth, memory.width, read).sites
        }
        _ => Sites(0),
    }
}

/// The bits of a value that carry information.
pub(crate) fn bits(api: &'static Api, value: Value<'_>) -> u32 {
    match Type::of(api, value) {
        Some(Type::Integer { .. }) => extent(api, value).width,
        Some(Type::Memory { .. }) | None => 0,
        Some(aggregate) => aggregate.width() as u32,
    }
}

pub(crate) fn choices(api: &'static Api, array: Value<'_>) -> u64 {
    match Type::of(api, array) {
        Some(Type::Array { length, .. }) => length,
        _ => unreachable!("a verified array_get reads an array"),
    }
}

/// A register takes the hold path of a mux as its enable, and a constant as its reset.
pub(crate) fn register_absorbs(mux: Operation<'_>) -> bool {
    let api = mux.api;
    let mut value = mux.results()[0];
    let arms = &mux.operands()[1..];
    while value.has_one_use(api) {
        let user = value.users(api).next().expect("the value has one use");
        match OpKind::read(user) {
            Some(OpKind::Mux) if user.operands()[0] != value => value = user.results()[0],
            Some(OpKind::Register(_)) => {
                let held = user.results()[0];
                return arms
                    .iter()
                    .any(|arm| *arm == held || constant(api, *arm).is_some());
            }
            _ => return false,
        }
    }
    false
}

/// What a register loads through its pins.
pub(crate) struct Loaded<'m> {
    /// The enables and resets.
    pub(crate) controls: Vec<Value<'m>>,
    pub(crate) data: Value<'m>,
    /// The muxes between `data` and the register, whose logic the pins replace.
    pub(crate) muxes: Vec<Value<'m>>,
}

impl<'m> Loaded<'m> {
    pub(crate) fn of(api: &'static Api, next: Value<'m>, held: Value<'m>) -> Self {
        let mut controls = Vec::new();
        let mut data = next;
        let mut muxes = Vec::new();
        while let Some(mux) = data.defining_operation(api) {
            let operands = mux.operands();
            let spare = |arm: Value<'m>| arm == held || constant(api, arm).is_some();
            data = match (OpKind::read(mux), operands.as_slice()) {
                (Some(OpKind::Mux), &[select, arm, other]) if spare(arm) || spare(other) => {
                    controls.push(select);
                    muxes.push(data);
                    match spare(arm) {
                        true => other,
                        false => arm,
                    }
                }
                _ => break,
            };
        }
        Self {
            controls,
            data,
            muxes,
        }
    }
}
