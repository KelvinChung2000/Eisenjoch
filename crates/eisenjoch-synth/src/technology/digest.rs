use std::fmt::{self, Display, Formatter};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::{Manifest, TechnologyError, MANIFEST};

/// The SHA-256 of the manifest of a technology and of the files that it lists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct Digest(String);

impl Display for Digest {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl Digest {
    pub(super) fn of(directory: &Path, manifest: &Manifest) -> Result<Self, TechnologyError> {
        let mut hash = Sha256::new();
        for file in std::iter::once(Path::new(MANIFEST)).chain(manifest.files()) {
            let path = directory.join(file);
            let bytes =
                std::fs::read(&path).map_err(|source| TechnologyError::Read { path, source })?;
            hash.update((bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        }
        Ok(Self(format!("{:x}", hash.finalize())))
    }
}

impl Manifest {
    fn files(&self) -> impl Iterator<Item = &Path> {
        let cells = self.cells.values().flat_map(super::Entry::files);
        let maps = self.maps.values();
        let maps = maps.flat_map(|map| map.files.iter().chain(&map.black_boxes));
        let constructions = self.constructions.values();
        let constructions = constructions.flat_map(super::ConstructionEntry::files);
        let single: [&PathBuf; 2] = [&self.black_boxes, &self.timing];
        let shared = maps.chain(&self.construction_helpers).chain(single);
        shared
            .map(PathBuf::as_path)
            .chain(cells)
            .chain(constructions)
    }
}
