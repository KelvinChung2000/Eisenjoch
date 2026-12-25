mod datapath;
mod elaboration;
mod error;
mod evaluation;
pub(crate) mod memory;
pub(crate) mod operator;
mod options;
mod reader;

use std::collections::BTreeMap;
use std::ops::Add;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Deserialize;

pub(crate) use datapath::{
    nodes_of, Arm, Consumer, Control, Datapath, Effect, InputPort, Level, Node, NodeId, PathBit,
    PathWord, PortBit, PortId, RegisterNode, Role, Trigger,
};
pub(crate) use error::Complaint;
pub use error::DescriptionError;
pub(crate) use options::{CellOption, Domains, Relation};

use crate::cell::{Cell, Setting};
use crate::ffi::Api;
use crate::target::{Blocks, Footprint, TargetCosts};
use crate::technology::{Devices, MapFile, ModuleHeader};
use crate::threads;

const DIRECTORY: &str = "cells";

/// What the manifest says about a cell with a description.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    /// The products that are worth the cell.
    pub(crate) minimum: Option<Minimum>,
    pub(crate) chain: Option<Chain>,
    pub(crate) shapes: Vec<ShapeEntry>,
}

/// A form in which the device has a cell.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShapeEntry {
    /// The LUT sites that the cell takes, in the unit of the LUT areas.
    area: f64,
    /// The type of BEL that holds the cell, for one that multiplies.
    pub(crate) bel: Option<String>,
    /// The number of these BELs.
    #[serde(default = "one")]
    bels: u64,
    /// The values of the parameters that change widths or depths.
    #[serde(default)]
    parameters: BTreeMap<String, u32>,
}

fn one() -> u64 {
    1
}

impl ShapeEntry {
    fn footprint(&self, devices: &Devices) -> Footprint {
        let blocks = self.bel.iter().map(|bel| devices.blocks(bel, self.bels));
        Footprint {
            area: self.area,
            blocks: blocks.fold(Blocks::NONE, Blocks::add),
        }
    }

    fn is_shape_of(&self, cell: &Cell<'_>) -> bool {
        self.parameters.iter().all(|(name, value)| {
            cell.parameters.iter().any(|(parameter, setting)| {
                let is_value = match setting {
                    Setting::Integer(constant) => constant.value() == (*value).into(),
                    Setting::Text(_) => false,
                };
                parameter == name && is_value
            })
        })
    }
}

/// The smallest widths of a product that is worth a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Minimum {
    pub(crate) operand: u32,
    pub(crate) result: u32,
}

/// The wires from the output of a cell to the input of its neighbour.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Chain {
    pub(crate) output: String,
    pub(crate) input: String,
    /// The number of cells in the longest chain.
    pub(crate) length: usize,
}

/// The generic cells of a technology that Verilog describes. A description is read
/// when a pass first needs it.
#[derive(Debug, Default)]
pub(crate) struct Descriptions {
    sources: Vec<Source>,
    read: Mutex<Option<Arc<[Description]>>>,
}

/// The files of one cell.
#[derive(Debug)]
struct Source {
    name: String,
    entry: Entry,
    /// What each shape takes of a device.
    footprints: Vec<Footprint>,
    file: MapFile,
    /// The module of the map file that takes the place of the cell.
    template: ModuleHeader,
}

/// A generic cell, with a datapath for each of its shapes.
#[derive(Clone, Debug)]
pub(crate) struct Description {
    pub(crate) name: String,
    pub(crate) minimum: Option<Minimum>,
    pub(crate) chain: Option<Chain>,
    pub(crate) options: Vec<CellOption>,
    pub(crate) starts: Vec<StartParameter>,
    pub(crate) shapes: Vec<Shape>,
}

/// A parameter that sets the start of registers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartParameter {
    pub(crate) name: String,
    pub(crate) width: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct Shape {
    pub(crate) footprint: Footprint,
    pub(crate) parameters: Vec<(String, u32)>,
    pub(crate) datapath: Datapath,
}

impl Descriptions {
    /// Finds the files of each cell in the directory of a technology.
    pub(crate) fn find(
        directory: &Path,
        entries: BTreeMap<String, Entry>,
        devices: &Devices,
        read: impl Fn(PathBuf) -> Result<MapFile, crate::TechnologyError>,
    ) -> Result<(Self, Vec<MapFile>), crate::TechnologyError> {
        let directory = directory.join(DIRECTORY);
        let mut sources = Vec::new();
        let mut maps = Vec::new();
        for (name, entry) in entries {
            let file = read(directory.join(format!("{name}.v")))?;
            let map = read(directory.join(format!("{name}_map.v")))?;
            let source = Source::new(format!("${name}"), entry, devices, file, &map);
            sources.push(source.map_err(crate::TechnologyError::Description)?);
            maps.push(map);
        }
        let descriptions = Self {
            sources,
            read: Mutex::default(),
        };
        Ok((descriptions, maps))
    }

    /// What the cell takes of a device, if it has a description.
    pub(crate) fn footprint(&self, cell: &Cell<'_>) -> Option<Footprint> {
        let source = self
            .sources
            .iter()
            .find(|source| source.name == cell.module)?;
        let shapes = source.entry.shapes.iter().zip(&source.footprints);
        let mut shapes = shapes.filter(|(shape, _)| shape.is_shape_of(cell));
        let (_, footprint) = shapes.next().expect("a cell has one of the shapes");
        Some(*footprint)
    }

    /// The descriptions, which the first call elaborates.
    pub(crate) fn read(
        &self,
        api: &'static Api,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<Arc<[Description]>, DescriptionError> {
        let mut read = self.read.lock().expect("no reader panicked");
        if let Some(read) = &*read {
            return Ok(Arc::clone(read));
        }
        let new = threads::map(&self.sources, |source| source.read(api, costs));
        let new = new.into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(Arc::clone(read.insert(new.into())))
    }
}

impl Source {
    fn new(
        name: String,
        entry: Entry,
        devices: &Devices,
        file: MapFile,
        map: &MapFile,
    ) -> Result<Self, DescriptionError> {
        let failure = |complaint| DescriptionError {
            path: file.path.clone(),
            complaint,
        };
        let find = |file: &MapFile| {
            let mut modules = file.modules.iter();
            modules.find(|module| module.name == name).cloned()
        };
        let missing = || Complaint::NoModule {
            module: name.clone(),
        };
        let header = find(&file).ok_or_else(|| failure(missing()))?;
        let template = find(map).ok_or_else(|| DescriptionError {
            path: map.path.clone(),
            complaint: missing(),
        })?;
        check(&header, &template, &entry, map).map_err(failure)?;
        let shapes = entry.shapes.iter();
        Ok(Self {
            name,
            footprints: shapes.map(|shape| shape.footprint(devices)).collect(),
            entry,
            file,
            template,
        })
    }

    fn header(&self) -> &ModuleHeader {
        let mut modules = self.file.modules.iter();
        let module = modules.find(|module| module.name == self.name);
        module.expect("the file defines the module")
    }

    fn is_shaped(&self, parameter: &str) -> bool {
        let mut shapes = self.entry.shapes.iter();
        shapes.any(|shape| shape.parameters.contains_key(parameter))
    }

    fn is_option(&self, port: &str) -> bool {
        self.template.port(port).is_none()
    }
}

/// Compares the ports and the parameters of a description with those of its map file.
fn check(
    header: &ModuleHeader,
    template: &ModuleHeader,
    entry: &Entry,
    map: &MapFile,
) -> Result<(), Complaint> {
    let map = || map.path.clone();
    let has = |module: &ModuleHeader, name: &str| {
        let mut parameters = module.parameters.iter();
        module.port(name).is_some() || parameters.any(|parameter| parameter == name)
    };
    if let Some(port) = header.ports.iter().find(|port| !has(template, &port.name)) {
        return Err(Complaint::PortWithoutMap {
            port: port.name.clone(),
            map: map(),
        });
    }
    let mut parameters = header.parameters.iter();
    if let Some(parameter) = parameters.find(|name| !template.parameters.contains(name)) {
        return Err(Complaint::ParameterWithoutMap {
            parameter: parameter.clone(),
            map: map(),
        });
    }
    let ports = template.ports.iter().map(|port| &port.name);
    let parameters = template.parameters.iter();
    let parameters = parameters.filter(|name| !template.specials.contains(*name));
    let mut names = ports.chain(parameters);
    if let Some(name) = names.find(|name| !has(header, name)) {
        return Err(Complaint::MapWithoutPort {
            name: name.clone(),
            map: map(),
        });
    }
    let Some(first) = entry.shapes.first() else {
        return Err(Complaint::NoShape);
    };
    for ShapeEntry {
        area, parameters, ..
    } in &entry.shapes
    {
        if !(area.is_finite() && *area >= 0.0) {
            return Err(Complaint::Area { area: *area });
        }
        let mut names = parameters.keys();
        if let Some(parameter) = names.find(|name| !header.parameters.contains(name)) {
            return Err(Complaint::UnknownShape {
                parameter: parameter.clone(),
            });
        }
        if !parameters.keys().eq(first.parameters.keys()) {
            return Err(Complaint::UnevenShapes);
        }
    }
    let ends = entry.chain.iter();
    let mut ends = ends.flat_map(|chain| [(&chain.output, "output"), (&chain.input, "input")]);
    match ends.find(|(port, _)| template.port(port).is_none() || header.port(port).is_none()) {
        Some((port, direction)) => Err(Complaint::UnknownChain {
            port: port.clone(),
            direction,
        }),
        None => Ok(()),
    }
}
