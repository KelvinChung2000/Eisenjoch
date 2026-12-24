use crate::accumulation::Accumulation;
use crate::ffi::Api;
use crate::known_bits::{constant, extent};
use crate::operation::{Operation, Value};
use crate::product::{Factor, Product};
use crate::target::{Resources, Sites, TargetCosts};
use crate::view::{HwModule, OpKind, Type};

/// The resources of a module without the bodies of its instances, where each
/// multiplication that can use DSPs does so.
pub(crate) fn resources(costs: &dyn TargetCosts, module: HwModule<'_>) -> Resources {
    let multipliers = module
        .operation()
        .body()
        .filter(|operation| OpKind::read(*operation) == Some(OpKind::Mul));
    let mut total = Resources {
        sites: logic_sites(costs, module),
        ..Resources::default()
    };
    for operation in multipliers {
        let multiplier = multiplier(costs, operation);
        total = total + multiplier;
        if let Some(accumulation) = Accumulation::of(operation) {
            let absorbed = accumulation.absorbed(costs, multiplier.dsps);
            total.sites = total.sites.saturating_sub(absorbed);
        }
    }
    total
}

/// The LUT sites of everything but the multiplications.
pub(crate) fn logic_sites(costs: &dyn TargetCosts, module: HwModule<'_>) -> Sites {
    module
        .operation()
        .body()
        .filter_map(|operation| Some(logic(costs, operation, &OpKind::read(operation)?)))
        .sum()
}

fn multiplier(costs: &dyn TargetCosts, operation: Operation<'_>) -> Resources {
    let api = operation.api;
    let operands = operation.operands();
    let width = operands[0].width(api);
    let mut partial = extent(api, operands[0]);
    let mut total = Resources::default();
    for operand in &operands[1..] {
        let Some(factor) = Factor::of(api, *operand) else {
            return Resources::default();
        };
        let product = Product::new(partial, factor, width);
        let cost = product
            .in_dsps(costs)
            .unwrap_or_else(|| product.in_luts(costs));
        total = total + cost.resources();
        partial = product.extent();
    }
    total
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
        OpKind::Add | OpKind::Sub => costs.adder(result()).sites * (operands.len() as u64 - 1),
        OpKind::ICmp(_) if variables < 2 => costs.comparison_with_constant(widest).sites,
        OpKind::ICmp(_) => costs.comparison(widest).sites,
        OpKind::Mux if register_absorbs(operation) => Sites(0),
        OpKind::Mux => costs.choices(result(), 1).sites,
        OpKind::ArrayGet => costs.choices(result(), choices(api, operands[0]) - 1).sites,
        OpKind::And | OpKind::Or | OpKind::Xor => {
            costs.gates(result(), variables.saturating_sub(1)).sites
        }
        OpKind::Parity => costs.gates(1, widest.into()).sites,
        OpKind::Shl | OpKind::ShrU | OpKind::ShrS if !is_constant(&operands[1]) => {
            let stages = result().next_power_of_two().trailing_zeros();
            costs.choices(result(), stages.into()).sites
        }
        OpKind::DivU | OpKind::DivS | OpKind::ModU | OpKind::ModS => {
            costs.adder(result()).sites * u64::from(result())
        }
        OpKind::Memory(memory) => costs.memory(memory.depth, memory.width).sites,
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
fn register_absorbs(mux: Operation<'_>) -> bool {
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
