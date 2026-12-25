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

use super::{Complaint, DescriptionError, ShapeEntry, DIRECTORY};
use crate::cell::Cell;
use crate::ffi::Api;
use crate::target::{Capacity, Footprint, TargetCosts};
use crate::technology::{Devices, MapFile, ModuleHeader};
use crate::TechnologyError;

/// What the manifest says about a memory cell with a description.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemoryEntry {
    pub(crate) shapes: Vec<ShapeEntry>,
}

/// The files of a memory cell.
#[derive(Debug)]
struct MemoryDescription {
    name: String,
    entry: MemoryEntry,
    /// What each shape takes of a device.
    footprints: Vec<Footprint>,
    file: MapFile,
    map: PathBuf,
    /// The module of the map file that takes the place of the cell.
    template: ModuleHeader,
}

/// The shapes that take blocks of the same kinds, or none. One elaboration reads them,
/// because the start of a second one takes as long as a shape.
#[derive(Debug, Default)]
pub(crate) struct Batch {
    /// The shapes of each description, all by their places.
    shapes: BTreeMap<usize, Vec<usize>>,
    footprints: Vec<Footprint>,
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
        devices: &Devices,
        read: impl Fn(PathBuf) -> Result<MapFile, TechnologyError>,
    ) -> Result<(Self, Vec<MapFile>), TechnologyError> {
        let directory = directory.join(DIRECTORY);
        let mut descriptions = Vec::new();
        let mut maps = Vec::new();
        for (name, entry) in entries {
            let file = read(directory.join(format!("{name}.v")))?;
            let map = read(directory.join(format!("{name}_map.v")))?;
            let description =
                MemoryDescription::new(format!("${name}"), entry, devices, file, &map);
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

    /// What the cell takes of a device, if it is one of these.
    pub(crate) fn footprint(&self, cell: &Cell<'_>) -> Option<Footprint> {
        let mut descriptions = self.descriptions.iter();
        let description = descriptions.find(|description| description.name == cell.module)?;
        let shapes = description.entry.shapes.iter().zip(&description.footprints);
        let mut shapes = shapes.filter(|(shape, _)| shape.is_shape_of(cell));
        let (_, footprint) = shapes.next().expect("a cell has one of the shapes");
        Some(*footprint)
    }

    /// The batches with the least that a memory in one of the shapes can cost. The
    /// cheapest one comes first.
    pub(crate) fn batches(&self, capacity: Capacity) -> Vec<(&Batch, f64)> {
        let batches = self.batches.iter().map(|batch| {
            let sites = batch.footprints.iter().map(|taken| taken.sites(capacity));
            (batch, sites.fold(f64::INFINITY, f64::min))
        });
        let mut batches: Vec<_> = batches.collect();
        batches.sort_by(|(_, left), (_, right)| left.total_cmp(right));
        batches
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
    fn of(descriptions: &[MemoryDescription]) -> Vec<Self> {
        let mut batches: BTreeMap<_, Self> = BTreeMap::new();
        for (at, description) in descriptions.iter().enumerate() {
            for (shape, taken) in description.footprints.iter().enumerate() {
                let batch = batches.entry(taken.blocks.kinds()).or_default();
                batch.shapes.entry(at).or_default().push(shape);
                batch.footprints.push(*taken);
            }
        }
        batches.into_values().collect()
    }
}

impl MemoryDescription {
    fn new(
        name: String,
        entry: MemoryEntry,
        devices: &Devices,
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
                footprints: (entry.shapes.iter())
                    .map(|shape| shape.footprint(devices))
                    .collect(),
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
        None
    }
}
