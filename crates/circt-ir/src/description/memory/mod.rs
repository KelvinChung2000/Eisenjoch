mod behaviour;
mod cell;
mod elaboration;
mod error;
mod gates;
mod ports;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use serde::Deserialize;

pub(crate) use cell::{
    ClockEdge, MemoryCell, MemoryShape, PortGroup, PortPins, PortVariant, ReadDuringWrite,
    ReadKind, RegisterValue, ResetGate, Shown, SyncOutput,
};
pub(crate) use error::MemoryComplaint;

use super::{Complaint, DescriptionError, DIRECTORY};
use crate::ffi::Api;
use crate::target::TargetCosts;
use crate::technology::{MapFile, ModuleHeader};
use crate::TechnologyError;

/// What the manifest says about a memory cell with a description.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemoryEntry {
    shapes: Vec<ShapeEntry>,
    /// What an option adds to the cost while it is not zero.
    #[serde(default)]
    option_costs: BTreeMap<String, f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ShapeEntry {
    cost: f64,
    /// The part of the cost that scales with the used data bits.
    #[serde(default)]
    scaled: f64,
    #[serde(default)]
    parameters: BTreeMap<String, u32>,
}

/// The files of a memory cell.
#[derive(Debug)]
struct MemoryDescription {
    name: String,
    entry: MemoryEntry,
    file: MapFile,
    map: PathBuf,
    /// The module of the map file that takes the place of the cell.
    template: ModuleHeader,
}

/// Shapes of similar cost, which one elaboration reads.
#[derive(Debug)]
pub(crate) struct Batch {
    /// The shapes of each description, all by their places.
    shapes: BTreeMap<usize, Vec<usize>>,
    /// The least that a memory in one of the shapes can cost.
    pub(crate) least_cost: f64,
    read: OnceLock<Vec<MemoryCell>>,
}

/// The memory cells of a technology. A pass reads the shapes that can be worth their
/// cost.
#[derive(Debug)]
pub(crate) struct MemoryCells {
    directory: PathBuf,
    descriptions: Vec<MemoryDescription>,
    batches: Vec<Batch>,
}

impl MemoryCells {
    /// Finds the files of each cell in the directory of a technology.
    pub(crate) fn find(
        directory: &Path,
        entries: BTreeMap<String, MemoryEntry>,
        read: impl Fn(PathBuf) -> Result<MapFile, TechnologyError>,
    ) -> Result<(Self, Vec<MapFile>), TechnologyError> {
        let directory = directory.join(DIRECTORY);
        let mut descriptions = Vec::new();
        let mut maps = Vec::new();
        for (name, entry) in entries {
            let file = read(directory.join(format!("{name}.v")))?;
            let map = read(directory.join(format!("{name}_map.v")))?;
            let description = MemoryDescription::new(format!("${name}"), entry, file, &map);
            descriptions.push(description.map_err(TechnologyError::Description)?);
            maps.push(map);
        }
        let batches = Batch::of(&descriptions);
        let cells = Self {
            directory,
            descriptions,
            batches,
        };
        Ok((cells, maps))
    }

    /// The batches in the order of their least cost.
    pub(crate) fn batches(&self) -> &[Batch] {
        &self.batches
    }

    /// The cells of a batch, which the first call elaborates.
    pub(crate) fn read<'t>(
        &'t self,
        batch: &'t Batch,
        api: &'static Api,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<&'t [MemoryCell], DescriptionError> {
        if let Some(cells) = batch.read.get() {
            return Ok(cells);
        }
        let cells = self.elaborate(&batch.shapes, api, costs)?;
        Ok(batch.read.get_or_init(|| cells))
    }
}

impl Batch {
    /// An elaboration has a fixed cost, so it takes at least this number of shapes.
    const SHAPES: usize = 4;
    /// The rise of the cost that starts the next batch.
    const RISE: f64 = 1.5;

    fn of(descriptions: &[MemoryDescription]) -> Vec<Self> {
        let shapes = descriptions
            .iter()
            .enumerate()
            .flat_map(|(at, description)| {
                let shapes = description.entry.shapes.iter().enumerate();
                shapes.map(move |(shape, entry)| (at, shape, entry.cost))
            });
        let mut shapes: Vec<_> = shapes.collect();
        shapes.sort_by(|(.., left), (.., right)| left.total_cmp(right));
        let mut starts = vec![0];
        for at in 1..shapes.len() {
            let (cost, last) = (shapes[at].2, shapes[at - 1].2);
            let is_full = at - starts[starts.len() - 1] >= Self::SHAPES;
            let fills_another = shapes.len() - at >= Self::SHAPES;
            if cost > last * Self::RISE && is_full && fills_another {
                starts.push(at);
            }
        }
        let ends = starts.iter().skip(1).copied().chain([shapes.len()]);
        let batches = starts.iter().zip(ends).map(|(start, end)| {
            let mut batch = Self {
                shapes: BTreeMap::new(),
                least_cost: f64::INFINITY,
                read: OnceLock::new(),
            };
            for &(at, shape, _) in &shapes[*start..end] {
                let least_cost = descriptions[at].entry.least_cost(shape);
                batch.shapes.entry(at).or_default().push(shape);
                batch.least_cost = batch.least_cost.min(least_cost);
            }
            batch
        });
        let mut batches: Vec<_> = batches.collect();
        batches.sort_by(|left, right| left.least_cost.total_cmp(&right.least_cost));
        batches
    }
}

impl MemoryDescription {
    fn new(
        name: String,
        entry: MemoryEntry,
        file: MapFile,
        map: &MapFile,
    ) -> Result<Self, DescriptionError> {
        let header = |file: &MapFile| {
            let mut modules = file.modules.iter();
            let module = modules.find(|module| module.name == name).cloned();
            module.ok_or_else(|| DescriptionError {
                path: file.path.clone(),
                complaint: Complaint::NoModule {
                    module: name.clone(),
                },
            })
        };
        let template = header(map)?;
        match entry.check(&header(&file)?, &template, map) {
            Some(complaint) => Err(DescriptionError {
                path: file.path.clone(),
                complaint,
            }),
            None => Ok(Self {
                name,
                entry,
                file,
                map: map.path.clone(),
                template,
            }),
        }
    }

    fn header(&self) -> &ModuleHeader {
        let mut modules = self.file.modules.iter();
        let module = modules.find(|module| module.name == self.name);
        module.expect("the file defines the module")
    }
}

impl MemoryEntry {
    /// The least that a memory in cells of a shape can cost.
    fn least_cost(&self, shape: usize) -> f64 {
        let ShapeEntry { cost, scaled, .. } = self.shapes[shape];
        let options = self.option_costs.values();
        cost - scaled + options.map(|cost| cost.min(0.0)).sum::<f64>()
    }

    /// Compares the description with its map file and with the manifest.
    fn check(
        &self,
        header: &ModuleHeader,
        template: &ModuleHeader,
        map: &MapFile,
    ) -> Option<Complaint> {
        let map = || map.path.clone();
        let mut parameters = header.parameters.iter();
        if let Some(parameter) = parameters.find(|name| !template.parameters.contains(name)) {
            return Some(Complaint::ParameterWithoutMap {
                parameter: parameter.clone(),
                map: map(),
            });
        }
        let ports = template.ports.iter().map(|port| &port.name);
        let mut names = ports.chain(&template.parameters);
        let is_known = |name: &str| {
            header.port(name).is_some() || header.parameters.iter().any(|known| known == name)
        };
        if let Some(name) = names.find(|name| !is_known(name)) {
            return Some(Complaint::MapWithoutPort {
                name: name.clone(),
                map: map(),
            });
        }
        let shapes = self.shapes.iter();
        let mut parameters = shapes.flat_map(|shape| shape.parameters.keys());
        if let Some(parameter) = parameters.find(|name| !header.parameters.contains(name)) {
            return Some(Complaint::UnknownShape {
                parameter: parameter.clone(),
            });
        }
        let Some(first) = self.shapes.first() else {
            return Some(MemoryComplaint::NoShape.into());
        };
        let is_even = |shape: &ShapeEntry| shape.parameters.keys().eq(first.parameters.keys());
        if !self.shapes.iter().all(is_even) {
            return Some(MemoryComplaint::UnevenShapes.into());
        }
        let is_option = |name: &str| {
            header.port(name).is_some() && template.parameters.iter().any(|known| known == name)
        };
        let mut options = self.option_costs.keys();
        let option = options.find(|name| !is_option(name))?;
        Some(
            MemoryComplaint::UnknownOption {
                option: option.clone(),
            }
            .into(),
        )
    }
}
