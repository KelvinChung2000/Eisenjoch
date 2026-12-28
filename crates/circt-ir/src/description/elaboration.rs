use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Arc;

use super::source::Files;
use super::{Complaint, DescriptionError};
use crate::ffi::Api;
use crate::target::TargetCosts;
use crate::technology::elaboration::{module_with, place_of, Instantiation};
use crate::technology::MapFile;
use crate::view::HwModule;
use crate::{Circt, Context, Error, VerilogSources};

const TOP: &str = "eisenjoch_descriptions";

/// A copy of the module of a description, with values for its parameters.
pub(super) struct Copy<'t> {
    pub(super) files: &'t Files,
    pub(super) shape: usize,
    /// The value of each start parameter.
    pub(super) starts: Vec<String>,
}

/// Elaborates the copies in one design, because the start of a second one takes as long
/// as a copy. Returns what `read` finds in their modules after the passes.
pub(super) fn elaborate<T>(
    copies: &[Copy<'_>],
    passes: Option<&str>,
    api: &'static Api,
    costs: &Arc<dyn TargetCosts>,
    read: impl FnOnce(&[HwModule<'_>]) -> Result<T, DescriptionError>,
) -> Result<T, DescriptionError> {
    let functions = copies.iter().map(|copy| {
        let function = &copy.files.function;
        (function.path.as_path(), function)
    });
    let functions: BTreeMap<&Path, &MapFile> = functions.collect();
    let import = |error| {
        let starts = copies.iter().flat_map(|copy| copy.files.starts());
        let starts: BTreeSet<_> = starts.collect();
        let mut paths = functions.keys();
        let first = paths.next().expect("there is a copy");
        let directory = first.parent().expect("the file is in a directory");
        DescriptionError {
            path: match paths.next() {
                None => first.to_path_buf(),
                Some(_) => directory.to_owned(),
            },
            complaint: Complaint::Import {
                starts: starts.into_iter().map(str::to_owned).collect(),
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
    let texts = functions.values();
    let texts = texts.map(|function| function.text_with_names(std::iter::empty()));
    let texts = texts.chain([module_with(TOP, &instances(copies))]);
    let mut files = Vec::new();
    for (index, text) in texts.enumerate() {
        let path = directory.path().join(format!("file_{index}.v"));
        std::fs::write(&path, text).map_err(temporary)?;
        files.push(path);
    }
    let circt = Circt { api };
    let context = Context::new(&circt, Arc::clone(costs));
    let sources = VerilogSources {
        files,
        top: TOP.to_owned(),
    };
    let mut design = context.import_verilog(&sources).map_err(import)?;
    if let Some(passes) = passes {
        design.run_passes(passes).map_err(import)?;
    }
    let modules = design.hw_modules();
    let modules = modules.filter_map(|module| Some((place_of(module.name())?, module)));
    let modules: HashMap<usize, _> = modules.collect();
    let modules: Vec<_> = (0..copies.len()).map(|index| modules[&index]).collect();
    read(&modules)
}

fn instances<'t>(copies: &'t [Copy<'_>]) -> Vec<Instantiation<'t>> {
    let instances = copies.iter().map(|copy| {
        let Files {
            name,
            entry,
            header,
            ..
        } = copy.files;
        let starts = copy.files.starts().into_iter();
        let starts = starts.zip(copy.starts.iter().cloned());
        Instantiation {
            module: name,
            ports: &header.ports,
            parameters: entry.shapes[copy.shape].settings().chain(starts).collect(),
        }
    });
    instances.collect()
}
