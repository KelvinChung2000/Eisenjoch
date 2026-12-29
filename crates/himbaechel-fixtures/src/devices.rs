use super::{source_first, two_tile};
use himbaechel_chipdb::chipdb::FormatVersion;
use himbaechel_device::Device;
use rstest::fixture;

#[fixture]
pub fn device(#[default(FormatVersion::V6)] version: FormatVersion) -> Device {
    Device::from_bytes(&two_tile::file(version)).expect("the fixture is a device")
}

#[fixture]
pub fn source_first_device(#[default(FormatVersion::V6)] version: FormatVersion) -> Device {
    Device::from_bytes(&source_first::file(version)).expect("the fixture is a device")
}
