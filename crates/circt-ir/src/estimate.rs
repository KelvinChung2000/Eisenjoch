use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use crate::accumulation::absorbed_adders;
use crate::ffi::Api;
use crate::known_bits::{constant, extent};
use crate::operation::{Operation, Value};
use crate::product::{Factor, Product};
use crate::target::{AddedLogic, Blocks, DspId, Read, Resources, Sites, TargetCosts};
use crate::view::{Design, HwModule, Memory, OpKind, RecursiveInstance, Type};
use crate::word::Word;

/// What a design takes of its device, and what is free. Each module records what holds its
/// memories, because `techmap` replaces the cells that show it.
pub(crate) struct DesignResources<'m> {
    instances: HashMap<&'m str, u64>,
    device: Resources,
    used: Resources,
}

impl<'m> DesignResources<'m> {
    /// Counts what holds the memories and shift registers that are mapped.
    pub(crate) fn of_memories(
        design: &Design<'m>,
        costs: &dyn TargetCosts,
    ) -> Result<Self, RecursiveInstance> {
        let counts = design.instance_counts()?;
        let used = counts.iter();
        let used = used.map(|(module, instances)| module.memory_resources() * *instances);
        Ok(Self {
            device: costs.device().resources(),
            used: used.sum(),
            instances: counts
                .into_iter()
                .map(|(module, instances)| (HwModule::name(&module), instances))
                .collect(),
        })
    }

    /// Estimates everything but the multiplications. The memories that are not mapped go to
    /// blocks until none is left, the largest first, then to LUTs, and to registers last.
    pub(crate) fn without_products(
        design: &Design<'m>,
        costs: &dyn TargetCosts,
    ) -> Result<Self, RecursiveInstance> {
        let mut resources = Self::of_memories(design, costs)?;
        for module in design.modules() {
            let logic = Resources {
                sites: logic_sites(costs, module),
                ..Resources::default()
            };
            resources.take(module, logic);
        }
        let memories = design.modules().flat_map(|module| {
            let memories = memories(costs, module).into_iter();
            memories.map(move |memory| (module, memory))
        });
        let mut memories: Vec<_> = memories.collect();
        memories.sort_by_key(|(_, memory)| Reverse(memory.bits));
        for (module, memory) in memories {
            let free = resources.free_in_each(module);
            let mut ways = memory.ways.into_iter();
            let way = ways.find(|way| way.fit_in(free));
            resources.take(module, way.expect("registers take no blocks"));
        }
        Ok(resources)
    }

    pub(crate) fn used(&self) -> Resources {
        self.used
    }

    /// What is free for one instance of a module, where all instances get as much.
    pub(crate) fn free_in_each(&self, module: HwModule<'m>) -> Resources {
        self.device.saturating_sub(self.used) / self.instances[module.name()]
    }

    /// Gives `resources` to each instance of a module, which records them.
    pub(crate) fn hold_memory(&mut self, module: HwModule<'m>, resources: Resources) {
        assert!(resources.fit_in(self.free_in_each(module)));
        if resources != Resources::default() {
            self.take(module, resources);
            module.set_memory_resources(module.memory_resources() + resources);
        }
    }

    fn take(&mut self, module: HwModule<'m>, resources: Resources) {
        self.used = self.used + resources * self.instances[module.name()];
    }
}

/// The resources of a design, where each multiplication that can use DSPs does so.
pub(crate) fn resources(
    costs: &dyn TargetCosts,
    design: &Design<'_>,
) -> Result<Resources, RecursiveInstance> {
    let mut resources = DesignResources::without_products(design, costs)?;
    let mut absorbed = Sites(0);
    for module in design.modules() {
        let (products, saved) = products(costs, module);
        resources.take(module, products);
        absorbed = absorbed + saved * resources.instances[module.name()];
    }
    let used = resources.used();
    Ok(Resources {
        sites: used.sites.saturating_sub(absorbed),
        ..used
    })
}

/// The resources of the multiplications of a module, and the LUT sites of the adders that
/// their DSPs take in.
fn products(costs: &dyn TargetCosts, module: HwModule<'_>) -> (Resources, Sites) {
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
    (multipliers.into_iter().sum(), absorbed)
}

struct UnmappedMemory {
    bits: u64,
    /// What it can take, with the way that the mapping prefers first.
    ways: Vec<Resources>,
}

fn memories(costs: &dyn TargetCosts, module: HwModule<'_>) -> Vec<UnmappedMemory> {
    let operations = || module.operation().body();
    let memories = operations().filter_map(|operation| match OpKind::read(operation) {
        Some(OpKind::Memory(memory)) => Some((operation.results()[0], memory)),
        _ => None,
    });
    let memories: Vec<_> = memories.collect();
    if memories.is_empty() {
        return Vec::new();
    }
    let api = module.operation().api;
    let held: HashSet<_> = operations()
        .filter_map(|operation| match OpKind::read(operation) {
            Some(OpKind::Register(register)) => {
                Some(Loaded::of(api, register.next, operation.results()[0]).data)
            }
            _ => None,
        })
        .collect();
    let reads_after_clock = |memory: Value<'_>| {
        let mut results = memory.users(api).flat_map(Operation::results);
        results.all(|word| word.has_one_use(api) && held.contains(&word))
    };
    let unmapped = memories.into_iter().map(|(value, memory)| {
        let Memory { depth, width, .. } = memory;
        let after_clock = memory.read_latency > 0 || reads_after_clock(value);
        let reads = [Read::AfterClock, Read::AfterAddress];
        let reads = reads.into_iter().skip(usize::from(!after_clock));
        let in_cells = reads.map(|read| costs.memory(depth, width, read).resources());
        let words = depth as usize * width as usize;
        let in_registers =
            AddedLogic::registers(words) + AddedLogic::choice(words - width as usize);
        let in_registers = Resources {
            sites: Sites(costs.added_logic(in_registers).ceil() as u64),
            ..Resources::default()
        };
        UnmappedMemory {
            bits: depth * u64::from(width),
            ways: in_cells.chain([in_registers]).collect(),
        }
    });
    unmapped.collect()
}

/// The LUT sites of the logic of a module, without multiplications and memories.
fn logic_sites(costs: &dyn TargetCosts, module: HwModule<'_>) -> Sites {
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
