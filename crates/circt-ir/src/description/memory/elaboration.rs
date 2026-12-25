use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::Arc;

use num_bigint::BigUint;

use super::behaviour::{Reader, StartParameter};
use super::cell::{MemoryCell, MemoryShape};
use super::gates::GateReader;
use super::ports::{InputKind, Module};
use super::{Complaint, DescriptionError, MemoryCells, MemoryDescription, ShapeEntry};
use crate::ffi::Api;
use crate::target::{Footprint, TargetCosts};
use crate::view::HwModule;
use crate::{Circt, Context, Error, VerilogSources};

const TOP: &str = "eisenjoch_memories";
/// The width of the values that show where a start parameter goes.
const START_WIDTH: usize = 512;

/// A value whose bits show no order, and whose lowest bit is set.
fn pattern(parameter: usize) -> BigUint {
    let words = START_WIDTH / 64;
    let words = (0..words).flat_map(|word| {
        let seed = (parameter * words + word + 1) as u64;
        let mixed = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mixed = (mixed ^ mixed >> 31).wrapping_mul(0x94d0_49bb_1331_11eb);
        [mixed as u32, (mixed >> 32) as u32]
    });
    BigUint::new(words.collect()) | BigUint::from(1_u32)
}

/// The shapes of one description that an elaboration reads.
struct Selection<'t> {
    description: &'t MemoryDescription,
    shapes: Vec<(&'t ShapeEntry, Footprint)>,
    starts: Vec<StartParameter>,
}

impl MemoryCells {
    /// Elaborates the modules for each shape, and reads what their ports do.
    pub(super) fn elaborate(
        &self,
        shapes: &BTreeMap<usize, Vec<usize>>,
        api: &'static Api,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<Vec<MemoryCell>, DescriptionError> {
        let selections = shapes.iter().map(|(description, shapes)| {
            let description = &self.descriptions[*description];
            let shapes = shapes.iter().map(|shape| {
                (
                    &description.entry.shapes[*shape],
                    description.footprints[*shape],
                )
            });
            Selection::new(description, shapes.collect())
        });
        let selections: Vec<_> = selections.collect();

        let import = |error| {
            let starts = selections.iter().flat_map(|selection| &selection.starts);
            let path = match &selections[..] {
                [selection] => &selection.description.file.path,
                _ => &self.directory,
            };
            DescriptionError {
                path: path.clone(),
                complaint: Complaint::Import {
                    starts: starts.map(|start| start.name.clone()).collect(),
                    error: Box::new(error),
                },
            }
        };
        let temporary = |source| {
            import(Error::Temporary {
                path: std::env::temp_dir(),
                source,
            })
        };
        let directory = tempfile::tempdir().map_err(temporary)?;
        let path = directory.path().join("shapes.v");
        std::fs::write(&path, top(&selections)).map_err(temporary)?;
        let files = selections.iter();
        let files = files.map(|selection| selection.description.file.path.clone());
        let circt = Circt { api };
        let context = Context::new(&circt, Arc::clone(costs));
        let sources = VerilogSources {
            files: files.chain([path]).collect(),
            top: TOP.to_owned(),
        };
        let design = context.import_verilog(&sources).map_err(import)?;
        let modules: HashMap<_, _> = design
            .hw_modules()
            .filter_map(|module| Some((module.name().rsplit_once("shape_")?.1, module)))
            .collect();

        let cells = selections.iter().enumerate().map(|(place, selection)| {
            let shapes = 0..selection.shapes.len();
            let modules = shapes.map(|shape| modules[instance(place, shape).as_str()]);
            let cells = selection.read(modules.collect());
            cells.map_err(|complaint| DescriptionError {
                path: selection.description.file.path.clone(),
                complaint,
            })
        });
        Ok(cells.collect::<Result<Vec<_>, _>>()?.concat())
    }
}

/// The name of an instance behind `shape_`.
fn instance(selection: usize, shape: usize) -> String {
    format!("{selection}_{shape}")
}

/// A module with an instance for each shape.
fn top(selections: &[Selection<'_>]) -> String {
    let mut top = format!("module {TOP}();\n");
    for (place, selection) in selections.iter().enumerate() {
        let Selection {
            description,
            shapes,
            starts,
        } = selection;
        let ports = description.header().ports.iter();
        let ports: Vec<_> = ports.map(|port| format!(".\\{} ()", port.name)).collect();
        for (at, (shape, _)) in shapes.iter().enumerate() {
            let shape = shape.parameters.iter();
            let shape = shape.map(|(name, value)| format!(".\\{name} ({value})"));
            let starts = starts.iter().map(|start| {
                let StartParameter { name, value } = start;
                format!(".\\{name} ({START_WIDTH}'h{value:x})")
            });
            let settings: Vec<_> = shape.chain(starts).collect();
            let settings = match settings.is_empty() {
                true => String::new(),
                false => format!("#({}) ", settings.join(", ")),
            };
            writeln!(
                top,
                "  (* keep_hierarchy *) \\{} {settings}shape_{} ({});",
                description.name,
                instance(place, at),
                ports.join(", ")
            )
            .expect("a String takes any text");
        }
    }
    top + "endmodule\n"
}

impl<'t> Selection<'t> {
    fn new(description: &'t MemoryDescription, shapes: Vec<(&'t ShapeEntry, Footprint)>) -> Self {
        let parameters = description.header().parameters.iter();
        let starts = parameters.filter(|name| !shapes[0].0.parameters.contains_key(*name));
        let starts = starts.enumerate().map(|(at, name)| StartParameter {
            name: name.clone(),
            value: pattern(at),
        });
        Self {
            description,
            starts: starts.collect(),
            shapes,
        }
    }

    /// Reads the module of each shape. The shapes that behave alike are one cell.
    fn read(&self, modules: Vec<HwModule<'_>>) -> Result<Vec<MemoryCell>, Complaint> {
        let description = self.description;
        let mut shapes = Vec::new();
        for (at, ((entry, footprint), module)) in self.shapes.iter().zip(modules).enumerate() {
            let gates = GateReader::read(module)?;
            let mut outputs = gates.outputs.iter().map(|(name, _)| name);
            if let Some(port) = outputs.find(|name| description.kind(name) != InputKind::Port) {
                return Err(Complaint::PortWithoutMap {
                    port: port.clone(),
                    map: description.map.clone(),
                });
            }
            let inputs = gates.inputs.iter();
            let kinds = inputs.map(|input| description.kind(&input.name)).collect();
            shapes.push((at, entry, *footprint, Module { gates, kinds }));
        }
        shapes.sort_by_key(|(.., module)| std::cmp::Reverse(module.gates.width));
        let mut start_of = BTreeMap::new();
        let mut read = Vec::new();
        for (at, entry, footprint, module) in &shapes {
            let behaviour = Reader {
                module,
                starts: &self.starts,
                start_of: &mut start_of,
            }
            .read()?;
            let shape = MemoryShape {
                parameters: entry.parameters.clone().into_iter().collect(),
                address_bits: module.gates.address_bits,
                width: module.gates.width,
                lane: behaviour.lane,
                footprint: *footprint,
            };
            read.push((*at, shape, behaviour));
        }
        let mut starts = self.starts.iter().map(|start| &start.name);
        if let Some(parameter) = starts.find(|name| !start_of.values().any(|known| known == *name))
        {
            return Err(Complaint::HiddenShape {
                parameter: parameter.clone(),
            });
        }
        read.sort_by_key(|(at, ..)| *at);
        let mut cells: Vec<MemoryCell> = Vec::new();
        for (_, shape, behaviour) in read {
            let mut known = cells.iter_mut();
            match known.find(|cell| cell.groups == behaviour.groups) {
                Some(cell) => cell.shapes.push(shape),
                None => cells.push(MemoryCell {
                    name: description.name.clone(),
                    shapes: vec![shape],
                    shared_clocks: behaviour.shared_clocks,
                    groups: behaviour.groups,
                }),
            }
        }
        Ok(cells)
    }
}

impl MemoryDescription {
    fn kind(&self, input: &str) -> InputKind {
        if self.template.port(input).is_some() {
            InputKind::Port
        } else if self.template.parameters.iter().any(|name| name == input) {
            InputKind::Parameter
        } else {
            InputKind::Unknown
        }
    }
}
