use std::collections::HashMap;
use std::sync::Arc;
use std::thread;

use super::curve::{Curve, Point};
use super::samples::{Factors, Form, Sample, BITWISE_WIDTH};
use super::{Bitwise, BlockShape, Measured, Memory, TechnologyCosts};
use crate::cell::Declarations;
use crate::description::memory::ReadKind;
use crate::logic::Network;
use crate::passes::cover_luts::{mapped, Mapped};
use crate::passes::map_cells::{laws_of_dsps, split};
use crate::passes::{SAMPLE_CELLS, SAMPLE_LOGIC, SAMPLE_MEMORIES, SAMPLE_MEMORIES_IN_REGISTERS};
use crate::target::{
    AddedLogic, Blocks, Choice, Cost, Delay, Delays, Device, Dsp, DspAdder, DspDelays, Extent,
    LutLibrary, Multiplier, Picoseconds, Read, Sites, TargetCosts,
};
use crate::technology::Technology;
use crate::threads;
use crate::view::HwModule;
use crate::{Circt, Context, Error};

/// Costs grow in straight lines between these widths, and after the last one.
const SUM_WIDTHS: [u32; 3] = [4, 8, 16];
const COMPARISON_WIDTHS: [u32; 4] = [4, 8, 16, 32];
/// The width of the operators that show one number for all widths.
const TYPICAL_WIDTH: u32 = 16;
const DEPTHS: [u64; 3] = [16, 64, 512];
/// Without memory cells, each word needs its own registers.
const DEPTHS_IN_REGISTERS: [u64; 1] = [16];

/// The laws of the cells that multiply, while nothing is measured yet.
struct Unmeasured {
    device: Device,
    dsps: Vec<Dsp>,
}

impl TargetCosts for Unmeasured {
    fn device(&self) -> &Device {
        &self.device
    }

    fn adder(&self, _: u32) -> Cost {
        Cost::default()
    }

    fn subtractor(&self, _: u32) -> Cost {
        Cost::default()
    }

    fn adder_of_choice(&self, _: u32, _: Choice) -> Cost {
        Cost::default()
    }

    fn mux(&self, _: u32, _: Choice) -> Cost {
        Cost::default()
    }

    fn choices(&self, _: u32, _: u64) -> Sites {
        Sites(0)
    }

    fn gates(&self, _: u32, _: u64) -> Sites {
        Sites(0)
    }

    fn added_logic(&self, _: AddedLogic) -> f64 {
        0.0
    }

    fn memory(&self, _: u64, _: u32, _: Read) -> Cost {
        Cost::default()
    }

    fn comparison(&self, _: u32) -> Cost {
        Cost::default()
    }

    fn comparison_with_constant(&self, _: u32) -> Cost {
        Cost::default()
    }

    fn dsps(&self) -> &[Dsp] {
        &self.dsps
    }

    fn multiplier(&self, left: Extent, right: Extent, width: u32) -> Option<Multiplier> {
        split::multiplier(self, [left, right], width)
    }

    fn delays(&self) -> Delays {
        Delays {
            register: Picoseconds(0),
            lut: Picoseconds(1),
            lut_inputs: 2.0,
            leaves_in_adder: 1.0,
        }
    }
}

/// The area and the slowest paths of a sample.
#[derive(Clone, Copy, Debug)]
struct Measurement {
    area: f64,
    blocks: Blocks,
    paths: Mapped,
}

impl Measurement {
    fn delay(&self) -> Picoseconds {
        self.paths.to_outputs
    }

    fn of_each_bit(&self) -> Bitwise {
        Bitwise {
            area: self.area / f64::from(BITWISE_WIDTH),
            delay: self.delay(),
        }
    }
}

type Measurements = HashMap<Sample, Measurement>;

/// Samples that go through the passes together, which choose cells by `costs`.
struct Batch {
    costs: Arc<dyn TargetCosts>,
    samples: Vec<Sample>,
    /// The passes that take the samples to generic cells and logic.
    pipelines: Vec<&'static str>,
}

pub(super) fn measured(
    circt: &Circt,
    technology: &Arc<Technology>,
    device: &Device,
) -> Result<Measured, Error> {
    let device = device.with_endless_memories();
    let unmeasured = |dsps| {
        Arc::new(Unmeasured {
            device: device.of_one_site(),
            dsps,
        })
    };
    thread::scope(|scope| {
        let start = |batch: Batch| scope.spawn(move || measure(circt, technology, &batch));
        let operators = start(operators(unmeasured(Vec::new())));
        let without_dsps: Arc<dyn TargetCosts> = unmeasured(Vec::new());
        let blocks = scope.spawn(move || BlockShape::all(circt, technology, &without_dsps));
        let dsps = laws(circt, technology, unmeasured(Vec::new()))?;
        let products: Vec<_> = dsps
            .iter()
            .map(|dsp| start(Batch::of(dsp, unmeasured(vec![dsp.clone()]))))
            .collect();
        let measured = Measured::of(&threads::join(operators)?, technology.luts());
        let measured = Arc::new(measured);
        let costs = TechnologyCosts::new(Arc::clone(&measured), device.clone());
        let found = measure(circt, technology, &memories(technology, Arc::new(costs)))?;
        let measured = Arc::into_inner(measured).expect("the samples are mapped");
        let dsps = dsps.into_iter().zip(products).map(|(dsp, products)| {
            let delays = Factors::of(&dsp).delays(&dsp, &threads::join(products)?);
            Ok(Dsp { delays, ..dsp })
        });
        Ok(Measured {
            memories: Memory::all(&found),
            blocks_for_memories: threads::join(blocks)?,
            dsps: dsps.collect::<Result<_, Error>>()?,
            ..measured
        })
    })
}

impl Batch {
    /// The samples with the products of one kind of cell.
    fn of(dsp: &Dsp, costs: Arc<Unmeasured>) -> Self {
        Self {
            costs,
            samples: Factors::of(dsp).samples(dsp),
            pipelines: vec![SAMPLE_CELLS],
        }
    }
}

fn laws(
    circt: &Circt,
    technology: &Arc<Technology>,
    costs: Arc<Unmeasured>,
) -> Result<Vec<Dsp>, Error> {
    let context = Context::new(circt, costs.clone());
    let module = context.parse("hw.module @empty() { hw.output }")?;
    let module = module.hw_modules().next().expect("the text has a module");
    let costs: Arc<dyn TargetCosts> = costs;
    Ok(laws_of_dsps(technology, &costs, module)?)
}

fn operators(costs: Arc<Unmeasured>) -> Batch {
    let sums = SUM_WIDTHS.map(|width| {
        [
            Sample::Adder(width),
            Sample::Subtractor(width),
            Sample::AdderOfChoice(Choice::TwoValues, width),
            Sample::AdderOfChoice(Choice::Digit, width),
        ]
    });
    let comparisons = COMPARISON_WIDTHS.map(|width| {
        [
            Sample::Comparison(width),
            Sample::ComparisonWithConstant(width),
        ]
    });
    let mut samples = sums.concat();
    samples.extend(comparisons.concat());
    samples.extend([
        Sample::TwoAdders(TYPICAL_WIDTH),
        Sample::Mux(Choice::TwoValues),
        Sample::Mux(Choice::Digit),
        Sample::Select,
        Sample::Register,
    ]);
    Batch {
        costs,
        samples,
        pipelines: vec![SAMPLE_CELLS],
    }
}

fn memories(technology: &Technology, costs: Arc<dyn TargetCosts>) -> Batch {
    let (depths, pipeline) = match technology.cells.memories(&*costs).is_empty() {
        true => (DEPTHS_IN_REGISTERS.as_slice(), SAMPLE_MEMORIES_IN_REGISTERS),
        false => (DEPTHS.as_slice(), SAMPLE_MEMORIES),
    };
    let samples = [Read::AfterAddress, Read::AfterClock]
        .into_iter()
        .flat_map(|read| depths.iter().map(move |depth| Sample::Memory(read, *depth)));
    Batch {
        costs,
        samples: samples.collect(),
        pipelines: vec![pipeline, SAMPLE_CELLS],
    }
}

impl Form {
    /// The sum with one product more than a cell adds up.
    fn in_two_cells(adder: DspAdder) -> Self {
        Self::Sum {
            products: adder.products + 1,
        }
    }
}

impl Factors {
    /// The widest unsigned operands of one cell.
    fn of(dsp: &Dsp) -> Self {
        let [left, right] = dsp.widths.widest([false; 2]);
        Self { left, right }
    }

    fn samples(self, dsp: &Dsp) -> Vec<Sample> {
        let mut forms = vec![Form::Alone, Form::Registered];
        if let Some(adder) = dsp.adder {
            forms.extend([Form::BeforeLogic, Form::WithLateAddend]);
            forms.push(Form::in_two_cells(adder));
        }
        let samples = forms.into_iter().map(|form| Sample::Product(form, self));
        samples.collect()
    }

    fn delays(self, dsp: &Dsp, found: &Measurements) -> DspDelays {
        let paths = |form| found[&Sample::Product(form, self)].paths;
        let delay = |form| paths(form).to_outputs;
        let multiply = delay(Form::Alone);
        let registered = paths(Form::Registered);
        let of_adder = |delay: &dyn Fn(DspAdder) -> Picoseconds| dsp.adder.map_or_default(delay);
        DspDelays {
            multiply,
            multiply_to_register: registered.to_cells,
            registered_product: registered.to_outputs,
            accumulate: of_adder(&|_| {
                delay(Form::WithLateAddend).saturating_sub(delay(Form::BeforeLogic))
            }),
            cascade: of_adder(&|adder| delay(Form::in_two_cells(adder)).saturating_sub(multiply)),
        }
    }
}

/// Maps the samples in one design.
fn measure(
    circt: &Circt,
    technology: &Arc<Technology>,
    batch: &Batch,
) -> Result<Measurements, Error> {
    let costs = &batch.costs;
    let context = Context::new(circt, Arc::clone(costs));
    let context = context.with_technology(Arc::clone(technology));
    let name = |index: usize| format!("sample_{index}");
    let samples = &batch.samples;
    let texts = samples.iter().enumerate();
    let texts: String = texts
        .map(|(index, sample)| sample.text(&name(index)))
        .collect();
    let mut design = context.parse(&texts)?;
    let mut footprints: HashMap<String, (f64, Blocks)> = HashMap::new();
    for pipeline in &batch.pipelines {
        design.run_passes(pipeline)?;
        let declarations = Declarations::of(&design.design());
        for module in design.hw_modules() {
            let cells = module.operation().body();
            let cells = cells.filter_map(|operation| declarations.cell(operation));
            let cells = cells.filter_map(|cell| technology.cells.footprint(&cell));
            let (area, blocks) = footprints.entry(module.name().to_owned()).or_default();
            for cell in cells {
                *area += cell.area;
                *blocks = *blocks + cell.blocks;
            }
        }
    }
    design.run_passes(SAMPLE_LOGIC)?;

    let declarations = Declarations::of(&design.design());
    let modules = design.hw_modules().map(|module| (module.name(), module));
    let modules: HashMap<_, _> = modules.collect();
    let modules: Vec<_> = (0..samples.len())
        .map(|index| modules[name(index).as_str()])
        .collect();
    for module in &modules {
        check_timing(technology, &declarations, *module)?;
    }
    let paths = mapped(
        &**costs,
        technology,
        &declarations,
        &modules,
        Network::mapped,
    );
    let paths = paths.map_err(|failure| Error::Sample(failure.to_string()))?;
    let paths = samples.iter().zip(modules).zip(paths);
    let measurements = paths.map(|((sample, module), paths)| {
        let (area, blocks) = footprints[module.name()];
        let measurement = Measurement {
            area: area + f64::from(paths.lut_area),
            blocks,
            paths,
        };
        (*sample, measurement)
    });
    Ok(measurements.collect())
}

fn check_timing(
    technology: &Technology,
    declarations: &Declarations<'_>,
    module: HwModule<'_>,
) -> Result<(), Error> {
    let cells = module.operation().body();
    let mut cells = cells.filter_map(|operation| declarations.cell(operation));
    match cells.find(|cell| technology.timing(&cell.module).is_none()) {
        Some(cell) => Err(Error::NoTiming { cell: cell.module }),
        None => Ok(()),
    }
}

impl BlockShape {
    fn all(
        circt: &Circt,
        technology: &Technology,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<Vec<Self>, Error> {
        let batches = technology.cells.memories(&**costs).into_iter();
        let batches = batches.filter(|(batch, _)| batch.blocks() != Blocks::NONE);
        let mut shapes = Vec::new();
        for (batch, _) in batches {
            for cell in technology.cells.read(batch, circt.api, costs)? {
                let variants = cell.groups.iter().flat_map(|group| &group.variants);
                let mut reads = variants.filter_map(|variant| variant.read);
                let reads_without_clock = reads.any(|read| read == ReadKind::Asynchronous);
                shapes.extend(cell.shapes.iter().map(|shape| Self {
                    shape: shape.clone(),
                    reads_without_clock,
                }));
            }
        }
        Ok(shapes)
    }
}

impl Memory {
    fn all(found: &Measurements) -> Vec<Self> {
        let memories = found.iter().filter_map(|(sample, measurement)| {
            let Sample::Memory(read, depth) = *sample else {
                return None;
            };
            Some(Self {
                read,
                depth,
                cost: measurement.of_each_bit(),
                takes_blocks: measurement.blocks != Blocks::NONE,
            })
        });
        let mut memories: Vec<_> = memories.collect();
        memories.sort_by_key(|memory| (memory.depth, memory.read));
        memories
    }
}

impl Measured {
    /// The costs of the operators, without memories and cells that multiply.
    fn of(found: &Measurements, luts: &LutLibrary) -> Self {
        let typical = found[&Sample::Adder(TYPICAL_WIDTH)];
        let two_adders = found[&Sample::TwoAdders(TYPICAL_WIDTH)].delay();
        let lowest_bit = two_adders.saturating_sub(typical.delay());
        let sum = |sample: &dyn Fn(u32) -> Sample| {
            let points = SUM_WIDTHS.map(|width| {
                let Measurement { area, paths, .. } = found[&sample(width)];
                let plain = found[&Sample::Adder(width)].delay();
                let delay = paths.to_outputs;
                let lowest_bit = (lowest_bit + delay).saturating_sub(plain).min(delay);
                Point {
                    width,
                    sites: area,
                    delay: Delay {
                        lowest_bit,
                        carry: delay.saturating_sub(lowest_bit),
                    },
                }
            });
            Curve::through(&points)
        };
        let comparison = |sample: &dyn Fn(u32) -> Sample| {
            let points = COMPARISON_WIDTHS.map(|width| {
                let measurement = found[&sample(width)];
                Point {
                    width,
                    sites: measurement.area,
                    delay: Delay::of_all_bits(measurement.delay()),
                }
            });
            Curve::through(&points)
        };
        let is_free = |choice| {
            let sum = found[&Sample::AdderOfChoice(choice, TYPICAL_WIDTH)];
            sum.area <= typical.area
        };
        let inputs = luts.cheap_inputs();
        let largest = luts.cost(inputs);
        Self {
            adder: sum(&Sample::Adder),
            subtractor: sum(&Sample::Subtractor),
            adder_of_two_values: sum(&|width| Sample::AdderOfChoice(Choice::TwoValues, width)),
            adder_of_digit: sum(&|width| Sample::AdderOfChoice(Choice::Digit, width)),
            comparison: comparison(&Sample::Comparison),
            comparison_with_constant: comparison(&Sample::ComparisonWithConstant),
            two_values: found[&Sample::Mux(Choice::TwoValues)].of_each_bit(),
            digit: found[&Sample::Mux(Choice::Digit)].of_each_bit(),
            choice_area: found[&Sample::Select].of_each_bit().area / 3.0,
            gate_area: f64::from(largest.area) / (inputs as f64 - 1.0),
            register_area: found[&Sample::Register].area,
            memories: Vec::new(),
            blocks_for_memories: Vec::new(),
            dsps: Vec::new(),
            delays: Delays {
                register: found[&Sample::Register].delay(),
                lut: mean_of_fastest(&largest.delays),
                lut_inputs: inputs as f64,
                leaves_in_adder: match [Choice::Digit, Choice::TwoValues].map(is_free) {
                    [true, _] => 5.0,
                    [false, true] => 3.0,
                    [false, false] => 1.0,
                },
            },
        }
    }
}

/// The inputs of a LUT that a slow path takes are its two fastest ones.
fn mean_of_fastest(delays: &[Picoseconds]) -> Picoseconds {
    let fastest = &delays[delays.len().saturating_sub(2)..];
    let sum: Picoseconds = fastest.iter().copied().sum();
    Picoseconds(sum.0 / fastest.len() as u64)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use rstest::rstest;

    use super::*;
    use crate::target::Capacity;
    use crate::technology::NetKind;
    use crate::timing::{Boundaries, Settling, TimedCells};

    /// The delays from the inputs `A[0]`, `A[1]` and so on of the module `$lut` in the map
    /// file, with the net.
    fn delays_through_map(
        circt: &Circt,
        technology: &Arc<Technology>,
        costs: &Arc<dyn TargetCosts>,
        inputs: usize,
    ) -> Vec<Picoseconds> {
        let context = Context::new(circt, Arc::clone(costs));
        let context = context.with_technology(Arc::clone(technology));
        let ports: Vec<_> = (0..inputs).map(|at| format!("in %a{at} : i1, ")).collect();
        let high_to_low: Vec<_> = (0..inputs).rev().map(|at| format!("%a{at}")).collect();
        let entries = 1 << inputs;
        let table: Vec<_> = (1..=entries)
            .map(|entry| (entry == entries).to_string())
            .collect();
        let design = format!(
            "hw.module @and({}out y : i1) {{
               %y = comb.truth_table {} -> [{}]
               hw.output %y : i1
             }}",
            ports.concat(),
            high_to_low.join(", "),
            table.join(", ")
        );
        let mut design = context.parse(&design).unwrap();
        let passes = "map-truth-tables,techmap{map=cells},canonicalize";
        design.run_passes(passes).unwrap();
        let declarations = Declarations::of(&design.design());
        let cells = TimedCells {
            nets: NetKind::Operator,
            technology,
            declarations: &declarations,
        };
        let module = design.hw_modules().next().unwrap();
        let mut body = module.operation().body();
        let cell = body.find(|operation| declarations.cell(*operation).is_some());
        let output = cell.unwrap().results()[0];
        let boundaries = Boundaries::of(&**costs, cells, module);
        let Settling::ByBit(bits) = boundaries.settling(output).unwrap() else {
            panic!("the cell has no delays");
        };
        let ports = module.ports().into_iter().take(inputs);
        let delays = ports.map(|port| {
            let mut paths = bits[0].paths.iter();
            paths.find(|path| path.source == port.value).unwrap().delay
        });
        delays.collect()
    }

    #[rstest]
    #[case::xc7("xc7")]
    #[case::fabulous("fabulous")]
    #[ignore = "requires CIRCT_ROOT with a CIRCT release"]
    fn a_lut_has_the_delays_of_its_cell_and_the_net(#[case] name: &str) {
        #[expect(
            clippy::disallowed_methods,
            reason = "only this unit test reads the variable"
        )]
        let prefix = std::env::var_os("CIRCT_ROOT").expect("set CIRCT_ROOT");
        let circt = unsafe { Circt::load(Path::new(&prefix)) }.unwrap();
        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../technologies");
        let technology = Arc::new(Technology::load(&directory.join(name)).unwrap());
        let capacity = Capacity::new(Sites(1), Blocks::NONE).unwrap();
        let costs: Arc<dyn TargetCosts> = Arc::new(Unmeasured {
            device: Device::new(capacity, Sites(0), BTreeMap::new(), BTreeMap::new()),
            dsps: Vec::new(),
        });
        for inputs in 1..=technology.luts().max_inputs() {
            let delays = delays_through_map(&circt, &technology, &costs, inputs);
            assert_eq!(delays, technology.luts().cost(inputs).delays);
        }
    }
}
