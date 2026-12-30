mod curve;
mod file;
mod measurement;
mod samples;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::description::memory::MemoryShape;
use crate::passes::map_cells::split;
use crate::target::{
    AddedLogic, Blocks, Choice, Cost, Delay, Delays, Device, Dsp, Extent, Multiplier, Picoseconds,
    Read, Sites, TargetCosts,
};
use crate::technology::Technology;
use crate::{Circt, Error};
use curve::{whole, Curve};
pub use file::CostFileError;
use serde::{Deserialize, Serialize};

/// The logic of a design shares LUTs, so that they hold more gates and choices than those
/// of an operator alone.
const SHARED_GATES: f64 = 2.0;
const SHARED_CHOICES: f64 = 4.0 / 3.0;

/// What word-level operators cost with the cells of a technology. The mapping of small
/// designs shows it.
pub struct TechnologyCosts {
    measured: Arc<Measured>,
    device: Device,
    multipliers: Mutex<HashMap<(Extent, Extent, u32), Option<Multiplier>>>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Measured {
    adder: Curve,
    subtractor: Curve,
    adder_of_two_values: Curve,
    adder_of_digit: Curve,
    comparison: Curve,
    comparison_with_constant: Curve,
    two_values: Bitwise,
    digit: Bitwise,
    /// The area of a bit of a choice between two values, and of a gate.
    choice_area: f64,
    gate_area: f64,
    register_area: f64,
    memories: Vec<Memory>,
    blocks_for_memories: Vec<BlockShape>,
    /// Those of the technology that the device has.
    dsps: Vec<Dsp>,
    delays: Delays,
}

/// The cost of an operator whose bits do not depend on each other.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Bitwise {
    /// Of one bit.
    area: f64,
    delay: Picoseconds,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
struct Memory {
    read: Read,
    depth: u64,
    cost: Bitwise,
    /// Whether the sample is in blocks, which `cost` leaves out.
    takes_blocks: bool,
}

/// A shape of a memory cell that takes blocks.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct BlockShape {
    shape: MemoryShape,
    reads_without_clock: bool,
}

impl BlockShape {
    fn has(&self, read: Read) -> bool {
        read == Read::AfterClock || self.reads_without_clock
    }
}

impl Bitwise {
    fn at(self, width: u32) -> Cost {
        Cost {
            sites: whole(self.area * f64::from(width)),
            blocks: Blocks::NONE,
            delay: Delay::of_all_bits(self.delay),
        }
    }
}

impl TechnologyCosts {
    /// Maps the small designs to the cells of `technology`. The SDF file needs the delays
    /// of every cell in them.
    pub fn measure(
        circt: &Circt,
        technology: &Arc<Technology>,
        device: Device,
    ) -> Result<Self, Error> {
        let measured = measurement::measured(circt, technology, &device);
        let measured = measured.map_err(|error| Error::Costs(Box::new(error)))?;
        Ok(Self::new(Arc::new(measured), device))
    }

    /// The same costs on another device, which has the same cells of the technology.
    pub fn with_device(&self, device: Device) -> Result<Self, Error> {
        match device.offers_the_cells_of(&self.device) {
            true => Ok(Self::new(Arc::clone(&self.measured), device)),
            false => Err(Error::OtherCells),
        }
    }

    fn new(measured: Arc<Measured>, device: Device) -> Self {
        Self {
            measured,
            device,
            multipliers: Mutex::default(),
        }
    }
}

impl TargetCosts for TechnologyCosts {
    fn device(&self) -> &Device {
        &self.device
    }

    fn adder(&self, width: u32) -> Cost {
        self.measured.adder.at(width)
    }

    fn subtractor(&self, width: u32) -> Cost {
        self.measured.subtractor.at(width)
    }

    fn adder_of_choice(&self, width: u32, choice: Choice) -> Cost {
        match choice {
            Choice::TwoValues => self.measured.adder_of_two_values.at(width),
            Choice::Digit => self.measured.adder_of_digit.at(width),
        }
    }

    fn mux(&self, width: u32, choice: Choice) -> Cost {
        match choice {
            Choice::TwoValues => self.measured.two_values.at(width),
            Choice::Digit => self.measured.digit.at(width),
        }
    }

    fn choices(&self, width: u32, count: u64) -> Sites {
        whole(self.measured.choice_area * f64::from(width) * count as f64 / SHARED_CHOICES)
    }

    fn gates(&self, width: u32, count: u64) -> Sites {
        whole(self.measured.gate_area * f64::from(width) * count as f64 / SHARED_GATES)
    }

    fn added_logic(&self, logic: AddedLogic) -> f64 {
        self.measured.gate_area * logic.gates as f64 / SHARED_GATES
            + self.measured.choice_area * logic.choices as f64 / SHARED_CHOICES
            + self.measured.register_area * logic.registers as f64
    }

    /// Takes the smallest measured memory with enough words, or copies of the largest one.
    /// Blocks hold the memory if they are the smaller share of the device.
    fn memory(&self, depth: u64, width: u32, read: Read) -> Cost {
        let memories = self.measured.memories.iter();
        let mut memories = memories.filter(|memory| memory.read == read);
        let largest = memories.clone().next_back();
        let chosen = memories.find(|memory| depth <= memory.depth).or(largest);
        let chosen = chosen.expect("each kind of read has samples");
        let copies = depth.div_ceil(chosen.depth) as f64;
        let measured = Bitwise {
            area: chosen.cost.area * copies,
            ..chosen.cost
        }
        .at(width);
        let shapes = self.measured.blocks_for_memories.iter();
        let shapes = shapes.filter(|block| block.has(read));
        let blocks = shapes.map(|block| block.shape.blocks(depth, width));
        let sites_worth = |blocks: &Blocks| self.capacity().sites_worth(*blocks);
        let blocks = blocks.min_by(|left, right| sites_worth(left).total_cmp(&sites_worth(right)));
        match blocks {
            Some(blocks) if chosen.takes_blocks => Cost { blocks, ..measured },
            Some(blocks) if sites_worth(&blocks) < measured.sites.0 as f64 => Cost {
                sites: Sites(0),
                blocks,
                ..measured
            },
            _ => measured,
        }
    }

    fn comparison(&self, width: u32) -> Cost {
        self.measured.comparison.at(width)
    }

    fn comparison_with_constant(&self, width: u32) -> Cost {
        self.measured.comparison_with_constant.at(width)
    }

    fn dsps(&self) -> &[Dsp] {
        &self.measured.dsps
    }

    fn multiplier(&self, left: Extent, right: Extent, width: u32) -> Option<Multiplier> {
        let lock = || self.multipliers.lock().expect("no reader panicked");
        let key = (left, right, width);
        let known = lock().get(&key).copied();
        known.unwrap_or_else(|| {
            let multiplier = split::multiplier(self, [left, right], width);
            lock().insert(key, multiplier);
            multiplier
        })
    }

    fn delays(&self) -> Delays {
        self.measured.delays
    }
}
