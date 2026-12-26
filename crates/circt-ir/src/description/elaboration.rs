use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;
use std::sync::Arc;

use super::source::Source;
use super::{Complaint, DescriptionError};
use crate::ffi::Api;
use crate::target::TargetCosts;
use crate::view::HwModule;
use crate::{Circt, Context, Error, VerilogSources};

const TOP: &str = "eisenjoch_descriptions";

/// A copy of the module of a description, with values for its parameters.
pub(super) struct Copy<'t> {
    pub(super) source: &'t Source,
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
    let sources = copies.iter().map(|copy| (&copy.source.file, copy.source));
    let sources: HashMap<_, _> = sources.collect();
    let files: BTreeSet<_> = sources.keys().copied().cloned().collect();
    let import = |error| {
        let starts = sources.values().flat_map(|source| source.starts());
        let first = files.first().expect("there is a copy");
        let directory = first.parent().expect("the file is in a directory");
        DescriptionError {
            path: match files.len() {
                1 => first.clone(),
                _ => directory.to_owned(),
            },
            complaint: Complaint::Import {
                starts: starts.map(str::to_owned).collect(),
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
    let path = directory.path().join("copies.v");
    std::fs::write(&path, top(copies)).map_err(temporary)?;
    let circt = Circt { api };
    let context = Context::new(&circt, Arc::clone(costs));
    let sources = VerilogSources {
        files: files.iter().cloned().chain([path]).collect(),
        top: TOP.to_owned(),
    };
    let mut design = context.import_verilog(&sources).map_err(import)?;
    if let Some(passes) = passes {
        design.run_passes(passes).map_err(import)?;
    }
    let modules = design.hw_modules().filter_map(|module| {
        let (_, index) = module.name().rsplit_once("copy_")?;
        Some((index.parse().ok()?, module))
    });
    let modules: HashMap<usize, _> = modules.collect();
    let modules: Vec<_> = (0..copies.len()).map(|index| modules[&index]).collect();
    read(&modules)
}

/// A module with an instance for each copy.
fn top(copies: &[Copy<'_>]) -> String {
    let mut top = format!("module {TOP}();\n");
    for (index, copy) in copies.iter().enumerate() {
        let source = copy.source;
        let shape = source.entry.shapes[copy.shape].parameters.iter();
        let shape = shape.map(|(name, value)| format!(".\\{name} ({value})"));
        let starts = source.starts().into_iter().zip(&copy.starts);
        let starts = starts.map(|(name, value)| format!(".\\{name} ({value})"));
        let settings: Vec<_> = shape.chain(starts).collect();
        let settings = match settings.is_empty() {
            true => String::new(),
            false => format!("#({}) ", settings.join(", ")),
        };
        let ports = source.header.ports.iter();
        let ports: Vec<_> = ports.map(|port| format!(".\\{} ()", port.name)).collect();
        writeln!(
            top,
            "  (* keep_hierarchy *) \\{} {settings}copy_{index} ({});",
            source.name,
            ports.join(", ")
        )
        .expect("a String takes any text");
    }
    top + "endmodule\n"
}
