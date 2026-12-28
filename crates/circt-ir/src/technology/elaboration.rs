use std::path::PathBuf;

use tempfile::TempDir;

use super::{MapFile, TechnologyMap};
use crate::netlist::Netlist;
use crate::sv_elab;
use crate::{Error, VerilogSources};

const GENERIC_CELLS: &str = include_str!("generic.v");

/// The files of a technology as slang reads them.
pub(crate) struct Sources {
    directory: TempDir,
    files: Vec<PathBuf>,
}

impl Sources {
    pub(crate) fn new(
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
        self.files.iter().enumerate().map(|(index, file)| {
            let templates = self.templates.iter();
            let templates = templates.filter(|template| template.file == index);
            file.text_with_names(
                templates.map(|template| (&template.header, template.symbol.as_str())),
            )
        })
    }
}
