use std::borrow::Cow;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{Measured, TechnologyCosts};
use crate::json::CREATOR;
use crate::target::{Device, Missing};
use crate::technology::digest::Digest;
use crate::technology::Technology;

/// The measured costs of a technology, with what they depend on.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CostFile<'c> {
    creator: Cow<'c, str>,
    technology: Cow<'c, Digest>,
    /// The cells that the measured device cannot hold.
    missing: Cow<'c, BTreeMap<String, Missing>>,
    measured: Cow<'c, Measured>,
}

#[derive(Debug, thiserror::Error)]
pub enum CostFileError {
    #[error("cannot read the costs {path:?}: {source}. Write them with `eisenjoch costs`.")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path:?} does not hold costs: {source}. Write them again with `eisenjoch costs`.")]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    #[error("{path:?} was written by {found}, and this is {CREATOR}. Write it again with `eisenjoch costs`.")]
    OtherVersion { path: PathBuf, found: String },
    #[error("The files of the technology changed after {path:?} was written. Write it again with `eisenjoch costs`.")]
    OtherTechnology { path: PathBuf },
    #[error("{path:?} is for a device that has other cells of the technology. Write a file for this device with `eisenjoch costs`.")]
    OtherDevice { path: PathBuf },
}

impl TechnologyCosts {
    /// The text of a file that [`TechnologyCosts::read`] takes.
    pub fn to_json(&self, technology: &Technology) -> String {
        let file = CostFile {
            creator: Cow::Borrowed(CREATOR),
            technology: Cow::Borrowed(technology.digest()),
            missing: Cow::Borrowed(self.device.all_missing()),
            measured: Cow::Borrowed(&self.measured),
        };
        serde_json::to_string_pretty(&file).expect("the costs have text keys") + "\n"
    }

    /// Reads the costs that `eisenjoch costs` measured for the technology and a device with
    /// the same cells.
    pub fn read(
        path: &Path,
        technology: &Technology,
        device: Device,
    ) -> Result<Self, CostFileError> {
        let path = path.to_owned();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(source) => return Err(CostFileError::Read { path, source }),
        };
        let file: CostFile<'_> = match serde_json::from_str(&text) {
            Ok(file) => file,
            Err(source) => return Err(CostFileError::Json { path, source }),
        };
        if file.creator != CREATOR {
            let found = file.creator.into_owned();
            return Err(CostFileError::OtherVersion { path, found });
        }
        if *file.technology != *technology.digest() {
            return Err(CostFileError::OtherTechnology { path });
        }
        if *file.missing != *device.all_missing() {
            return Err(CostFileError::OtherDevice { path });
        }
        Ok(Self::new(Arc::new(file.measured.into_owned()), device))
    }
}
