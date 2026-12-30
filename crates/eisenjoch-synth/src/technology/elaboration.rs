use std::fmt::Write as _;
use std::path::PathBuf;

use tempfile::TempDir;

use super::map_file::PortHeader;
use super::{MapFile, TechnologyMap};
use crate::netlist::Netlist;
use crate::sv_elab;
use crate::{Error, VerilogSources};

const GENERIC_CELLS: &str = include_str!("generic.v");
/// In front of the place of a copy in the name of its instance.
const COPY: &str = "copy_";

/// The files of a technology as slang reads them.
pub(crate) struct Sources {
    directory: TempDir,
    files: Vec<PathBuf>,
}

impl Sources {
    pub(crate) fn new(
        black_boxes: &MapFile,
        texts: impl IntoIterator<Item = String>,
    ) -> Result<Self, Error> {
        Self::written(black_boxes, texts).map_err(|source| Error::Temporary {
            path: std::env::temp_dir(),
            source,
        })
    }

    fn written(
        black_boxes: &MapFile,
        texts: impl IntoIterator<Item = String>,
    ) -> std::io::Result<Self> {
        let mut sources = Self {
            directory: tempfile::tempdir()?,
            files: Vec::new(),
        };
        sources.add("generic.v", GENERIC_CELLS)?;
        sources.add("cells.v", &black_boxes.text)?;
        for (index, text) in texts.into_iter().enumerate() {
            sources.add(&format!("file_{index}.v"), &text)?;
        }
        Ok(sources)
    }

    fn add(&mut self, name: &str, text: &str) -> std::io::Result<()> {
        let path = self.directory.path().join(name);
        std::fs::write(&path, text)?;
        self.files.push(path);
        Ok(())
    }

    /// Elaborates the module `top` of `text`, and returns the modules below it.
    pub(crate) fn elaborate(&self, top: &str, text: &str) -> Result<Netlist, Error> {
        let path = self.directory.path().join("requests.v");
        std::fs::write(&path, text).map_err(|source| Error::Temporary {
            path: path.clone(),
            source,
        })?;
        let files = self.files.iter().cloned().chain([path]).collect();
        let mut netlist = sv_elab::elaborate(&VerilogSources {
            files,
            top: top.to_owned(),
        })?;
        netlist.modules.retain(|module| module.name != top);
        Ok(netlist)
    }
}

impl TechnologyMap {
    /// The files, where each template has a name of its own. So a template can instantiate
    /// the generic cell that it or another one maps.
    pub(crate) fn texts(&self) -> impl Iterator<Item = String> + '_ {
        let black_boxes = self.black_boxes.iter().map(|file| file.text.clone());
        let files = self.files.iter().enumerate().map(|(index, file)| {
            let templates = self.templates.iter();
            let templates = templates.filter(|template| template.file == index);
            file.text_with_names(
                templates.map(|template| (&template.header, template.symbol.as_str())),
            )
        });
        black_boxes.chain(files)
    }
}

/// An instance of a module that sv-elab keeps apart from the others.
pub(crate) struct Instantiation<'t> {
    pub(crate) module: &'t str,
    pub(crate) ports: &'t [PortHeader],
    /// The names of parameters, and their values in Verilog.
    pub(crate) parameters: Vec<(&'t str, String)>,
}

/// A module with these instances.
pub(crate) fn module_with(top: &str, instances: &[Instantiation<'_>]) -> String {
    let mut text = format!("module {top}();\n");
    for (place, instance) in instances.iter().enumerate() {
        let settings = instance.parameters.iter();
        let settings: Vec<_> = settings
            .map(|(name, value)| format!(".\\{name} ({value})"))
            .collect();
        let settings = match settings.is_empty() {
            true => String::new(),
            false => format!("#({}) ", settings.join(", ")),
        };
        let ports = instance.ports.iter();
        let ports: Vec<_> = ports.map(|port| format!(".\\{} ()", port.name)).collect();
        writeln!(
            text,
            "  (* keep_hierarchy *) \\{} {settings}{COPY}{place} ({});",
            instance.module,
            ports.join(", ")
        )
        .expect("a String takes any text");
    }
    text + "endmodule\n"
}

/// The place of the instance whose module sv-elab gives this name. The name ends with the
/// path of the instance.
pub(crate) fn place_of(module: &str) -> Option<usize> {
    let (_, place) = module.rsplit_once(COPY)?;
    place.parse().ok()
}
