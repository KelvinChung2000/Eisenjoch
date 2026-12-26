use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{Complaint, DescriptionError, Entry, ShapeEntry};
use crate::cell::Cell;
use crate::target::Footprint;
use crate::technology::{MapFile, ModuleHeader, NamedBels};
use crate::TechnologyError;

const DIRECTORY: &str = "cells";

/// The files of a cell, and what the manifest says about it.
#[derive(Debug)]
pub(super) struct Source {
    pub(super) name: String,
    pub(super) entry: Entry,
    /// What each shape takes of a device.
    pub(super) footprints: Vec<Footprint>,
    pub(super) file: PathBuf,
    pub(super) header: ModuleHeader,
    map: PathBuf,
    /// The module of the map file that takes the place of the cell.
    template: ModuleHeader,
}

/// Where the map file has an input of the description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::description) enum InputKind {
    Port,
    /// The cell gets the value as a parameter.
    Parameter,
    /// The map file lacks the input. Nobody knows its value.
    Unknown,
}

impl Source {
    /// Finds the files of the cell `name` in the directory of a technology. Returns the
    /// map file too.
    pub(super) fn find(
        directory: &Path,
        name: &str,
        entry: Entry,
        bels: &NamedBels,
    ) -> Result<(Self, MapFile), TechnologyError> {
        let directory = directory.join(DIRECTORY);
        let read = |file| MapFile::read(directory.join(file), BTreeMap::new());
        let file = read(format!("{name}.v"))?;
        let map = read(format!("{name}_map.v"))?;
        let name = format!("${name}");
        let module = |file: &MapFile| {
            let mut modules = file.modules.iter();
            let module = modules.find(|module| module.name == name).cloned();
            let error = || DescriptionError {
                path: file.path.clone(),
                complaint: Complaint::NoModule {
                    module: name.clone(),
                },
            };
            module.ok_or_else(|| TechnologyError::Description(error()))
        };
        let shapes = entry.shapes.iter();
        let source = Self {
            footprints: shapes.map(|shape| shape.footprint(bels)).collect(),
            header: module(&file)?,
            template: module(&map)?,
            file: file.path,
            map: map.path.clone(),
            name,
            entry,
        };
        let error = |complaint| TechnologyError::Description(source.error(complaint));
        source.check().map_err(error)?;
        Ok((source, map))
    }

    pub(super) fn error(&self, complaint: Complaint) -> DescriptionError {
        DescriptionError {
            path: self.file.clone(),
            complaint,
        }
    }

    pub(super) fn kind(&self, input: &str) -> InputKind {
        if self.template.port(input).is_some() {
            InputKind::Port
        } else if self.template.parameters.iter().any(|name| name == input) {
            InputKind::Parameter
        } else {
            InputKind::Unknown
        }
    }

    /// The parameters that the shapes do not list. They set the start of registers.
    pub(super) fn starts(&self) -> Vec<&str> {
        let shape = &self.entry.shapes[0].parameters;
        let parameters = self.header.parameters.iter();
        let starts = parameters.filter(|name| !shape.contains_key(*name));
        starts.map(String::as_str).collect()
    }

    /// What `cell` takes of a device, if it is this one.
    pub(super) fn footprint(&self, cell: &Cell<'_>) -> Option<Footprint> {
        if self.name != cell.module {
            return None;
        }
        let mut shapes = self.entry.shapes.iter().zip(&self.footprints);
        let shape = shapes.find(|(shape, _)| shape.is_shape_of(cell));
        let (_, footprint) = shape.expect("a cell has one of the shapes");
        Some(*footprint)
    }

    pub(super) fn port_without_map(&self, port: &str) -> Complaint {
        Complaint::PortWithoutMap {
            port: port.to_owned(),
            map: self.map.clone(),
        }
    }

    /// Compares the description with its map file and with the manifest.
    fn check(&self) -> Result<(), Complaint> {
        let Self {
            header, template, ..
        } = self;
        let mut parameters = header.parameters.iter();
        if let Some(parameter) = parameters.find(|name| !template.parameters.contains(name)) {
            return Err(Complaint::ParameterWithoutMap {
                parameter: parameter.clone(),
                map: self.map.clone(),
            });
        }
        let ports = template.ports.iter().map(|port| &port.name);
        let parameters = template.parameters.iter();
        let parameters = parameters.filter(|name| !template.specials.contains(*name));
        let mut names = ports.chain(parameters);
        let is_known =
            |name: &String| header.port(name).is_some() || header.parameters.contains(name);
        if let Some(name) = names.find(|name| !is_known(name)) {
            return Err(Complaint::MapWithoutPort {
                name: name.clone(),
                map: self.map.clone(),
            });
        }
        let shapes = &self.entry.shapes;
        let Some(first) = shapes.first() else {
            return Err(Complaint::NoShape);
        };
        for ShapeEntry {
            area,
            lut_pin,
            parameters,
            ..
        } in shapes
        {
            if !(area.is_finite() && *area >= 0.0) {
                return Err(Complaint::Area { area: *area });
            }
            if let (Some(pin), true) = (lut_pin, *area == 0.0) {
                return Err(Complaint::PinWithoutArea { pin: pin.clone() });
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
        let ends = self.entry.chain.iter();
        let mut ends = ends.flat_map(|chain| [(&chain.output, "output"), (&chain.input, "input")]);
        match ends.find(|(port, _)| template.port(port).is_none() || header.port(port).is_none()) {
            Some((port, direction)) => Err(Complaint::UnknownChain {
                port: port.clone(),
                direction,
            }),
            None => Ok(()),
        }
    }
}
