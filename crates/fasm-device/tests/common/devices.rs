use crate::common::{source_first, two_tile};
use fasm_device::Device;
use himbaechel_chipdb::chipdb::FormatVersion;
use rstest::fixture;

#[fixture]
pub fn device(#[default(FormatVersion::V6)] version: FormatVersion) -> Device {
    Device::from_bytes(&two_tile::file(version)).unwrap()
}

#[fixture]
pub fn source_first_device(#[default(FormatVersion::V6)] version: FormatVersion) -> Device {
    Device::from_bytes(&source_first::file(version)).unwrap()
}
