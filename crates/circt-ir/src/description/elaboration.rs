use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use super::datapath::{Datapath, Level};
use super::error::{Complaint, DescriptionError};
use super::reader::{options_of, read};
use super::{Description, Shape, Source, StartParameter};
use crate::ffi::Api;
use crate::target::TargetCosts;
use crate::{Circt, Context, Error, VerilogSources};

const TOP: &str = "eisenjoch_descriptions";
/// The passes that give a description the form of a design in front of the mapping.
const PIPELINE: &str = "canonicalize,cse";
/// The bits of a start parameter that the patterns tell apart.
const MAX_START: u32 = 64;
const ZEROS: &str = "'0";
const ONES: &str = "'1";

/// A copy of the module with values for its parameters.
struct Copy {
    shape: usize,
    /// The start parameter that differs from zero, and its pattern.
    start: Option<(usize, usize)>,
}

/// The values of a start parameter that together name each of its bits. The first two
/// find the bits that the parameter sets, the third one those within its limit, and
/// each of the others shows one bit of the index.
fn patterns() -> Vec<String> {
    let index_bits = MAX_START.trailing_zeros();
    let shown = (0..index_bits).map(|shown| {
        (0..MAX_START)
            .filter(|index| index >> shown & 1 == 1)
            .fold(0_u64, |pattern, index| pattern | 1 << index)
    });
    let words = std::iter::once(u64::MAX).chain(shown);
    let words = words.map(|word| format!("{MAX_START}'h{word:x}"));
    std::iter::once(ONES.to_owned()).chain(words).collect()
}

impl Source {
    /// Elaborates a copy of the module for each shape and each pattern of its start
    /// parameters, and reads their datapaths.
    pub(super) fn read(
        &self,
        api: &'static Api,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<Description, DescriptionError> {
        let result = self.elaborate(api, costs);
        result.map_err(|complaint| DescriptionError {
            path: self.file.path.clone(),
            complaint,
        })
    }

    fn elaborate(
        &self,
        api: &'static Api,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<Description, Complaint> {
        let shapes = self.shapes();
        let parameters = self.header().parameters.iter();
        let starts = parameters.filter(|name| !self.entry.shapes.contains_key(*name));
        let starts: Vec<_> = starts.collect();
        let patterns = patterns();
        let copies = (0..shapes.len()).flat_map(|shape| {
            let varied = (0..starts.len())
                .flat_map(|start| (0..patterns.len()).map(move |pattern| Some((start, pattern))));
            let copies = std::iter::once(None).chain(varied);
            copies.map(move |start| Copy { shape, start })
        });
        let copies: Vec<_> = copies.collect();

        let ports = self.header().ports.iter();
        let ports: Vec<_> = ports.map(|port| format!(".\\{} ()", port.name)).collect();
        let ports = ports.join(", ");
        let mut top = format!("module {TOP}();\n");
        for (index, copy) in copies.iter().enumerate() {
            let shape = shapes[copy.shape].iter();
            let shape = shape.map(|(name, value)| format!(".\\{name} ({value})"));
            let start = starts.iter().enumerate().map(|(at, name)| {
                let value = match copy.start {
                    Some((varied, pattern)) if varied == at => patterns[pattern].as_str(),
                    _ => ZEROS,
                };
                format!(".\\{name} ({value})")
            });
            let settings: Vec<_> = shape.chain(start).collect();
            let settings = match settings.is_empty() {
                true => String::new(),
                false => format!("#({}) ", settings.join(", ")),
            };
            writeln!(
                top,
                "  (* keep_hierarchy *) \\{} {settings}copy_{index} ({ports});",
                self.name
            )
            .expect("a String takes any text");
        }
        top += "endmodule\n";

        let import = |error| Complaint::Import {
            starts: starts.iter().map(|name| (*name).clone()).collect(),
            error: Box::new(error),
        };
        let temporary = |source| {
            import(Error::Temporary {
                path: std::env::temp_dir(),
                source,
            })
        };
        let directory = tempfile::tempdir().map_err(temporary)?;
        let path = directory.path().join("copies.v");
        std::fs::write(&path, top).map_err(temporary)?;
        let circt = Circt { api };
        let context = Context::new(&circt, Arc::clone(costs));
        let sources = VerilogSources {
            files: vec![self.file.path.clone(), path],
            top: TOP.to_owned(),
        };
        let mut design = context.import_verilog(&sources).map_err(import)?;
        design.run_passes(PIPELINE).map_err(import)?;
        let modules: HashMap<_, _> = design
            .hw_modules()
            .filter_map(|module| Some((module.name().rsplit_once("copy_")?.1, module)))
            .collect();

        let first = modules
            .get("0")
            .expect("the copies have at least one shape");
        let options = options_of(*first, |port| self.is_option(port))?;
        let mut widths = vec![0; starts.len()];
        let mut read_shapes = Vec::new();
        for (shape, parameters) in shapes.iter().enumerate() {
            let mut datapath: Option<Datapath> = None;
            let mut varied: Vec<Vec<Datapath>> = vec![Vec::new(); starts.len()];
            for (index, copy) in copies.iter().enumerate() {
                if copy.shape != shape {
                    continue;
                }
                let module = modules[index.to_string().as_str()];
                let copied = read(module, &options)?;
                match copy.start {
                    None => datapath = Some(copied),
                    Some((start, _)) => varied[start].push(copied),
                }
            }
            let mut datapath = datapath.expect("each shape has a copy without a pattern");
            for (start, copies) in varied.into_iter().enumerate() {
                let width = find_start(&mut datapath, start, starts[start], copies)?;
                widths[start] = width.max(widths[start]);
            }
            read_shapes.push(Shape {
                parameters: parameters.clone(),
                datapath,
            });
        }
        let starts = starts.into_iter().zip(widths);
        Ok(Description {
            name: self.name.clone(),
            minimum: self.entry.minimum,
            chain: self.entry.chain.clone(),
            options,
            starts: starts
                .map(|(name, width)| StartParameter {
                    name: name.clone(),
                    width,
                })
                .collect(),
            shapes: read_shapes,
        })
    }

    /// The combinations of the values that the manifest lists.
    fn shapes(&self) -> Vec<Vec<(String, u32)>> {
        let listed = self.entry.shapes.iter();
        listed.fold(vec![Vec::new()], |shapes, (name, values)| {
            let longer = shapes.iter().flat_map(|shape| {
                values.iter().map(move |value| {
                    let mut shape = shape.clone();
                    shape.push((name.clone(), *value));
                    shape
                })
            });
            longer.collect()
        })
    }
}

/// Finds the bits that a start parameter sets, from a copy of the datapath for each
/// pattern. Returns the width of the parameter.
fn find_start(
    datapath: &mut Datapath,
    parameter: usize,
    name: &str,
    mut copies: Vec<Datapath>,
) -> Result<u32, Complaint> {
    let shape = without_levels(datapath.clone());
    if (copies.iter()).any(|copy| without_levels(copy.clone()) != shape) {
        return Err(Complaint::HiddenShape {
            parameter: name.to_owned(),
        });
    }
    let mut levels: Vec<_> = (copies.iter_mut())
        .map(|copy| copy.levels_mut().map(|level| level.clone()))
        .collect();
    let mut width = 0;
    for level in datapath.levels_mut() {
        let varied = levels.iter_mut().map(|copy| copy.next());
        let varied: Option<Vec<_>> = varied.collect();
        let varied = varied.expect("the copies have the same registers");
        let [ones, within, index @ ..] = varied.as_slice() else {
            unreachable!("there are more than two patterns")
        };
        if ones == level {
            continue;
        }
        if (&*level, ones) != (&Level::Fixed(false), &Level::Fixed(true)) {
            return Err(Complaint::HiddenShape {
                parameter: name.to_owned(),
            });
        }
        if *within != Level::Fixed(true) {
            return Err(Complaint::WideStart {
                parameter: name.to_owned(),
                width: MAX_START,
            });
        }
        let bits = index.iter().rev();
        let bit = bits.fold(0, |bit, level| {
            bit << 1 | u32::from(*level == Level::Fixed(true))
        });
        *level = Level::Start { parameter, bit };
        width = width.max(bit + 1);
    }
    Ok(width)
}

fn without_levels(mut datapath: Datapath) -> Datapath {
    for level in datapath.levels_mut() {
        *level = Level::Unknown;
    }
    datapath
}
