use std::sync::Arc;

use super::datapath::{Datapath, Level};
use super::elaboration::{elaborate, Copy};
use super::error::{Complaint, DescriptionError};
use super::operator::Operator;
use super::reader::{options_of, read};
use super::source::{InputKind, Source};
use super::{Description, Shape, StartParameter};
use crate::ffi::Api;
use crate::target::{Blocks, TargetCosts};
use crate::view::HwModule;

/// The passes that give a description the form of a design in front of the mapping.
const PIPELINE: &str = "canonicalize,cse";
/// The bits of a start parameter that the patterns tell apart.
const MAX_START: u32 = 64;
/// The value of a start parameter that clears all registers.
const ZEROS: &str = "'0";
const ONES: &str = "'1";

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

impl Description {
    /// Elaborates a copy of the module for each shape and each pattern of its start
    /// parameters, and reads their datapaths.
    pub(super) fn read(
        source: &Source,
        api: &'static Api,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<Self, DescriptionError> {
        let files = &source.files;
        let ports = files.header.ports.iter().map(|port| &port.name);
        let mut unknown = ports.filter(|port| files.kind(port) == InputKind::Unknown);
        if let Some(port) = unknown.next() {
            return Err(files.error(files.port_without_map(port)));
        }
        let starts = files.starts().len();
        let patterns = patterns();
        let copies = (0..files.entry.shapes.len()).flat_map(|shape| {
            let zeros = vec![ZEROS.to_owned(); starts];
            let varied = (0..starts).flat_map(|start| {
                let zeros = &zeros;
                patterns.iter().map(move |pattern| {
                    let mut starts = zeros.clone();
                    starts[start].clone_from(pattern);
                    starts
                })
            });
            let varied: Vec<_> = varied.collect();
            let copies = std::iter::once(zeros).chain(varied);
            copies.map(move |starts| Copy {
                files,
                shape,
                starts,
            })
        });
        let copies: Vec<_> = copies.collect();
        elaborate(&copies, Some(PIPELINE), api, costs, |modules| {
            let description = Self::of(source, modules, patterns.len());
            description.map_err(|complaint| files.error(complaint))
        })
    }

    /// Reads the modules of each shape. The first one has all start parameters at zero,
    /// and `patterns` modules follow for each of them.
    fn of(source: &Source, modules: &[HwModule<'_>], patterns: usize) -> Result<Self, Complaint> {
        let Source {
            files,
            construction,
            footprints,
        } = source;
        let entry = &files.entry;
        let is_option = |port: &str| files.kind(port) == InputKind::Parameter;
        let options = options_of(modules[0], is_option)?;
        let starts = files.starts();
        let mut widths = vec![0; starts.len()];
        let mut shapes = Vec::new();
        let modules = modules.chunks(1 + starts.len() * patterns);
        for ((shape, footprint), modules) in entry.shapes.iter().zip(footprints).zip(modules) {
            let copies = modules.iter().map(|module| read(*module, &options));
            let copies = copies.collect::<Result<Vec<_>, _>>()?;
            let (datapath, varied) = copies.split_first().expect("each shape has a copy");
            let mut datapath = datapath.clone();
            let multiplies = matches!(datapath.anchor(), Some((_, Operator::Mul)));
            match (multiplies, entry.minimum) {
                (true, None) => return Err(Complaint::NoMinimum),
                (true, Some(_)) if footprint.blocks == Blocks::NONE => {
                    return Err(Complaint::NoBel {
                        map: files.map.clone(),
                        shape: shape.to_string(),
                    })
                }
                (false, Some(_)) => return Err(Complaint::LogicWithMinimum),
                _ => {}
            }
            for (start, copies) in varied.chunks(patterns).enumerate() {
                let width = find_start(&mut datapath, start, starts[start], copies.to_vec())?;
                widths[start] = width.max(widths[start]);
            }
            shapes.push(Shape {
                footprint: *footprint,
                parameters: shape.0.clone().into_iter().collect(),
                datapath,
            });
        }
        let starts = starts.into_iter().zip(widths);
        Ok(Self {
            name: files.name.clone(),
            minimum: entry.minimum,
            chain: construction.chain.clone(),
            options,
            starts: starts
                .map(|(name, width)| StartParameter {
                    name: name.to_owned(),
                    width,
                })
                .collect(),
            shapes,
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
