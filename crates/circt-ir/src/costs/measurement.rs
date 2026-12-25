use std::collections::HashMap;
use std::sync::Arc;
use std::thread;

use super::curve::{Curve, Point};
use super::samples::{Factors, Form, Sample, BITWISE_WIDTH};
use super::{Bitwise, Measured, Memory};
use crate::cell::{Cell, Declarations, Setting};
use crate::description::Description;
use crate::passes::cover_luts::{mapped, Mapped};
use crate::passes::map_cells::{laws_of_dsps, split};
use crate::passes::{SAMPLE_CELLS, SAMPLE_LOGIC, SAMPLE_MEMORIES, SAMPLE_MEMORIES_IN_REGISTERS};
use crate::target::{
    Blocks, Capacity, Choice, Cost, Delay, Delays, Dsp, DspAdder, DspDelays, Extent, LutLibrary,
    Multiplier, Picoseconds, Read, Sites, TargetCosts,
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
    dsps: Vec<Dsp>,
}

impl TargetCosts for Unmeasured {
    fn capacity(&self) -> Capacity {
        Capacity::new(Sites(1), Blocks::NONE).expect("the device has a site")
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

/// Samples that go through the passes together.
struct Batch {
    dsps: Vec<Dsp>,
    samples: Vec<Sample>,
    /// The passes that take the samples to generic cells and logic.
    pipelines: Vec<&'static str>,
}

pub(super) fn measured(circt: &Circt, technology: &Arc<Technology>) -> Result<Measured, Error> {
    let (dsps, found) = thread::scope(|scope| {
        let start = |batch: Batch| scope.spawn(move || measure(circt, technology, &batch));
        let mut threads = vec![start(memories(technology)), start(operators())];
        let dsps = laws(circt, technology)?;
        threads.extend(dsps.iter().map(Batch::of).map(start));
        let found = threads.into_iter().map(threads::join);
        let found = found.collect::<Result<Vec<_>, Error>>()?;
        Ok::<_, Error>((dsps, found))
    })?;
    let found: Measurements = found.into_iter().flatten().collect();
    let dsps = dsps.into_iter().map(|dsp| Dsp {
        delays: Factors::of(&dsp).delays(&dsp, &found),
        ..dsp
    });
    Ok(Measured::of(&found, technology.luts(), dsps.collect()))
}

impl Batch {
    /// The samples with the products of one kind of cell.
    fn of(dsp: &Dsp) -> Self {
        Self {
            dsps: vec![dsp.clone()],
            samples: Factors::of(dsp).samples(dsp),
            pipelines: vec![SAMPLE_CELLS],
        }
    }
}

fn laws(circt: &Circt, technology: &Arc<Technology>) -> Result<Vec<Dsp>, Error> {
    let costs = Arc::new(Unmeasured { dsps: Vec::new() });
    let context = Context::new(circt, costs.clone());
    let module = context.parse("hw.module @empty() { hw.output }")?;
    let module = module.hw_modules().next().expect("the text has a module");
    let costs: Arc<dyn TargetCosts> = costs;
    Ok(laws_of_dsps(technology, &costs, module)?)
}

fn operators() -> Batch {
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
        dsps: Vec::new(),
        samples,
        pipelines: vec![SAMPLE_CELLS],
    }
}

fn memories(technology: &Technology) -> Batch {
    let (depths, pipeline) = match technology.memories {
        Some(_) => (DEPTHS.as_slice(), SAMPLE_MEMORIES),
        None => (DEPTHS_IN_REGISTERS.as_slice(), SAMPLE_MEMORIES_IN_REGISTERS),
    };
    let samples = [Read::AfterAddress, Read::AfterClock]
        .into_iter()
        .flat_map(|read| depths.iter().map(move |depth| Sample::Memory(read, *depth)));
    Batch {
        dsps: Vec::new(),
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
        let of_adder =
            |delay: &dyn Fn(DspAdder) -> Picoseconds| dsp.adder.map(delay).unwrap_or_default();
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
    let costs: Arc<dyn TargetCosts> = Arc::new(Unmeasured {
        dsps: batch.dsps.clone(),
    });
    let context = Context::new(circt, Arc::clone(&costs));
    let context = context.with_technology(Arc::clone(technology));
    let name = |index: usize| format!("sample_{index}");
    let samples = &batch.samples;
    let texts = samples.iter().enumerate();
    let texts: String = texts
        .map(|(index, sample)| sample.text(&name(index)))
        .collect();
    let mut design = context.parse(&texts)?;
    for pipeline in &batch.pipelines {
        design.run_passes(pipeline)?;
    }

    let descriptions = technology.descriptions.read(circt.api, &costs)?;
    let areas: HashMap<_, _> = {
        let declarations = Declarations::of(&design.design());
        let modules = design.hw_modules();
        let areas = modules.map(|module| {
            let cells = module.operation().body();
            let cells = cells.filter_map(|operation| declarations.cell(operation));
            let areas = cells.filter_map(|cell| area_of(&descriptions, &cell));
            (module.name().to_owned(), areas.sum::<f64>())
        });
        areas.collect()
    };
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
    let paths = mapped(&*costs, technology, &declarations, &modules);
    let paths = paths.map_err(|failure| Error::Sample(failure.to_string()))?;
    let paths = samples.iter().zip(modules).zip(paths);
    let measurements = paths.map(|((sample, module), paths)| {
        let area = areas[module.name()] + f64::from(paths.lut_area);
        (*sample, Measurement { area, paths })
    });
    Ok(measurements.collect())
}

/// The area of a described cell. The others are memory cells.
fn area_of(descriptions: &[Description], cell: &Cell<'_>) -> Option<f64> {
    let mut descriptions = descriptions.iter();
    let description = descriptions.find(|description| description.name == cell.module)?;
    let has = |(name, value): &(String, u32)| {
        cell.parameters.iter().any(|(parameter, setting)| {
            let is_value = match setting {
                Setting::Integer(constant) => constant.value() == (*value).into(),
                Setting::Text(_) => false,
            };
            parameter == name && is_value
        })
    };
    let mut shapes = description.shapes.iter();
    let shape = shapes.find(|shape| shape.parameters.iter().all(has));
    Some(shape.expect("a cell has one of the shapes").area)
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

impl Measured {
    fn of(found: &Measurements, luts: &LutLibrary, dsps: Vec<Dsp>) -> Self {
        let typical = found[&Sample::Adder(TYPICAL_WIDTH)];
        let two_adders = found[&Sample::TwoAdders(TYPICAL_WIDTH)].delay();
        let lowest_bit = two_adders.saturating_sub(typical.delay());
        let sum = |sample: &dyn Fn(u32) -> Sample| {
            let points = SUM_WIDTHS.map(|width| {
                let Measurement { area, paths } = found[&sample(width)];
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
        let memories = found
            .iter()
            .filter_map(|(sample, measurement)| match sample {
                Sample::Memory(read, depth) => Some(Memory {
                    read: *read,
                    depth: *depth,
                    cost: measurement.of_each_bit(),
                }),
                _ => None,
            });
        let mut memories: Vec<_> = memories.collect();
        memories.sort_by_key(|memory| memory.depth);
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
            memories,
            dsps,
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
