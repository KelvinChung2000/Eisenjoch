use crate::common::{source_first, two_tile};
use himbaechel_chipdb::chipdb::FormatVersion;
use std::path::{Path, PathBuf};

pub struct Fixture {
    pub path: PathBuf,
    pub bytes: Vec<u8>,
}

/// The chip databases that the Python tests open.
pub fn fixtures() -> [Fixture; 2] {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/data");
    [
        Fixture {
            path: data.join("two-tile.bin"),
            bytes: two_tile::file(FormatVersion::V6),
        },
        Fixture {
            path: data.join("source-first.bin"),
            bytes: source_first::file(FormatVersion::V6),
        },
    ]
}
