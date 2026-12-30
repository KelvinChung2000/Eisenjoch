use std::path::{Path, PathBuf};

use super::construction::{Construction, Elaborated};
use super::{Complaint, DescriptionError, Entry, ShapeEntry};
use crate::cell::Cell;
use crate::target::{Footprint, LutLibrary};
use crate::technology::attributes::{Role, CHAIN_IN, CHAIN_OUT};
use crate::technology::known_cell::{TABLE, WIDTH};
use crate::technology::{KnownCell, MapFile, ModuleHeader, NamedBels};
use crate::TechnologyError;

/// The files of a cell, and what the manifest says about it.
#[derive(Debug)]
pub(super) struct Files {
    pub(super) name: String,
    pub(super) known: Option<KnownCell>,
    pub(super) entry: Entry,
    pub(super) function: MapFile,
    pub(super) header: ModuleHeader,
    pub(super) map: PathBuf,
    /// The module of the map file that takes the place of the cell.
    template: ModuleHeader,
}

/// The ports of a cell that dedicated wires connect to its neighbours.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ChainPorts<'t> {
    pub(super) output: &'t str,
    pub(super) input: &'t str,
}

/// A cell with what its map file builds it from.
#[derive(Debug)]
pub(super) struct Source {
    pub(super) files: Files,
    pub(super) construction: Construction,
    /// What each shape takes of a device.
    pub(super) footprints: Vec<Footprint>,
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

impl Files {
    /// Reads the files of the cell `name` in the directory of a technology. Returns the map
    /// file too.
    pub(super) fn read(
        directory: &Path,
        name: &str,
        entry: Entry,
    ) -> Result<(Self, MapFile), TechnologyError> {
        let read = |file, role| MapFile::read(directory.join(file), entry.defines.clone(), role);
        let function = read(&entry.function, Role::Function)?;
        let map = read(&entry.map, Role::Map)?;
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
        let files = Self {
            header: module(&function)?,
            template: module(&map)?,
            function,
            map: map.path.clone(),
            known: KnownCell::named(&name),
            name,
            entry,
        };
        let error = |complaint| TechnologyError::Description(files.error(complaint));
        files.check().map_err(error)?;
        Ok((files, map))
    }

    pub(super) fn error(&self, complaint: Complaint) -> DescriptionError {
        DescriptionError {
            path: self.function.path.clone(),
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

    /// The parameters that the shapes do not list. They set what registers and memories start with.
    pub(super) fn starts(&self) -> Vec<&str> {
        let shape = &self.entry.shapes[0];
        let parameters = self.header.parameters.iter();
        let starts = parameters.filter(|name| !shape.0.contains_key(*name));
        starts.map(String::as_str).collect()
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
        for shape in shapes {
            let mut names = shape.0.keys();
            if let Some(parameter) = names.find(|name| !header.parameters.contains(name)) {
                return Err(Complaint::UnknownShape {
                    parameter: parameter.clone(),
                });
            }
            if !shape.0.keys().eq(first.0.keys()) {
                return Err(Complaint::UnevenShapes);
            }
        }
        self.chain_ports()?;
        self.known.map_or(Ok(()), |known| self.check_known(known))
    }

    /// Compares the names in the headers, and the shapes, with what the passes write.
    fn check_known(&self, known: KnownCell) -> Result<(), Complaint> {
        let has_interface = |header: &ModuleHeader| {
            let parameters = header.parameters.iter();
            let mut parameters = parameters.filter(|name| !header.specials.contains(*name));
            let ports = [known.input(), known.output()];
            header.ports.len() == ports.len()
                && ports.iter().all(|port| header.port(port).is_some())
                && parameters.clone().count() == known.parameters().len()
                && parameters.all(|name| known.parameters().contains(&name.as_str()))
        };
        if !has_interface(&self.header) {
            return Err(Self::wrong_interface(&self.function.path, known));
        }
        if !has_interface(&self.template) {
            return Err(Self::wrong_interface(&self.map, known));
        }
        if known != KnownCell::Lut {
            return Ok(());
        }
        let shapes = &self.entry.shapes;
        let mut sized = (1..).zip(shapes);
        let is_gapless =
            sized.all(|(width, shape)| shape.0.len() == 1 && shape.0.get(WIDTH) == Some(&width));
        match is_gapless && (2..=LutLibrary::MAX_INPUTS).contains(&shapes.len()) {
            true => Ok(()),
            false => Err(Complaint::LutShapes),
        }
    }

    fn wrong_interface(file: &Path, known: KnownCell) -> Complaint {
        Complaint::KnownInterface {
            file: file.to_owned(),
            known,
        }
    }

    /// Compares the ports of the elaborated modules with what the passes write.
    pub(super) fn check_interface(&self, elaborated: &Elaborated) -> Result<(), Complaint> {
        let Some(known) = self.known else {
            return Ok(());
        };
        if !elaborated.function_fits(known) {
            return Err(Self::wrong_interface(&self.function.path, known));
        }
        match elaborated.map_fits(known) {
            true => Ok(()),
            false => Err(Self::wrong_interface(&self.map, known)),
        }
    }

    /// The parameters of a shape, and their values in Verilog. A LUT gets a table that fits
    /// its width, as it does in a design.
    pub(super) fn settings<'s>(&self, shape: &'s ShapeEntry) -> Vec<(&'s str, String)> {
        let mut settings: Vec<_> = shape.settings().collect();
        if self.known == Some(KnownCell::Lut) {
            settings.push((TABLE, format!("{}'d0", 1 << shape.0[WIDTH])));
        }
        settings
    }

    pub(super) fn chain_ports(&self) -> Result<Option<ChainPorts<'_>>, Complaint> {
        let [inputs, outputs] = [CHAIN_IN, CHAIN_OUT]
            .map(|attribute| self.header.ports_with(attribute).collect::<Vec<_>>());
        let (input, output) = match (inputs.as_slice(), outputs.as_slice()) {
            ([], []) => return Ok(None),
            ([input], [output]) => (*input, *output),
            _ => {
                return Err(Complaint::ChainEnds {
                    inputs: inputs.len(),
                    outputs: outputs.len(),
                })
            }
        };
        for port in [input, output] {
            if self.kind(port) != InputKind::Port {
                return Err(Complaint::ChainOption {
                    port: port.to_owned(),
                    map: self.map.clone(),
                });
            }
        }
        Ok(Some(ChainPorts { output, input }))
    }
}

impl Source {
    pub(super) fn new(files: Files, construction: Construction, bels: &NamedBels) -> Self {
        let takes_blocks = construction.takes_blocks();
        let shapes = construction.shapes.iter();
        let footprints = shapes.map(|shape| shape.footprint(takes_blocks.then_some(bels)));
        Self {
            footprints: footprints.collect(),
            files,
            construction,
        }
    }

    /// What `cell` takes of a device, if it is this one.
    pub(super) fn footprint(&self, cell: &Cell<'_>) -> Option<Footprint> {
        if self.files.name != cell.module {
            return None;
        }
        let mut shapes = self.files.entry.shapes.iter().zip(&self.footprints);
        let shape = shapes.find(|(shape, _)| shape.is_shape_of(cell));
        let (_, footprint) = shape.expect("a cell has one of the shapes");
        Some(*footprint)
    }
}
