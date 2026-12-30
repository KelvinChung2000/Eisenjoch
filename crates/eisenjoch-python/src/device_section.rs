//! The Python conversions of the device section of `eisenjoch.chipdb`.

use eisenjoch::chipdb::compiled_constids;
use himbaechel_chipdb::chipdb::{BelDataPod, ChipDb, ChipDbError, TileTypePod};
use himbaechel_chipdb::device_section::{
    with_device_section, DeviceSection, LutType, Site, TileType, Variant,
};
use himbaechel_chipdb::netlist::PortType;
use pyo3::prelude::*;
use pyo3::types::PyBytes;

use crate::conversions::{database_error, field, python_bytes, read_all};

/// The bytes of a chip database with a device section.
#[pyfunction]
#[pyo3(signature = (chip_data, *, section))]
pub(crate) fn add_device_section<'py>(
    chip_data: &Bound<'py, PyBytes>,
    section: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyBytes>> {
    let py = chip_data.py();
    let section = DeviceSection {
        luts: read_all(&field!(section, "luts")?, read_lut_type)?,
        tile_types: read_all(&field!(section, "tile_types")?, read_tile_type)?,
    };
    let chip_data = chip_data.as_bytes();
    let described = py.detach(|| with_device_section(&open(chip_data)?, &section));
    python_bytes(py, described)
}

/// The tile types of a chip database, with `pip_words` words of the extra data of each PIP.
#[pyfunction]
#[pyo3(signature = (chip_data, *, pip_words))]
pub(crate) fn read_chip_data(
    chip_data: &Bound<'_, PyBytes>,
    pip_words: u16,
) -> PyResult<PyChipData> {
    let py = chip_data.py();
    let chip = open(chip_data.as_bytes()).map_err(|error| database_error(&error))?;
    let tile_types = (0..chip.num_tile_types())
        .map(|index| tile_type(py, &chip, chip.tile_type_by_index(index as i32), pip_words))
        .collect::<PyResult<_>>()?;
    Ok(PyChipData {
        uarch: chip.uarch().to_owned(),
        tile_types,
    })
}

fn open(chip_data: &[u8]) -> Result<ChipDb, ChipDbError> {
    ChipDb::from_bytes_with_uarch_constids(chip_data, compiled_constids)
}

/// What a chip database says about its tile types. An index refers to a list of the tile type.
#[pyclass(name = "ChipData", get_all, frozen)]
pub(crate) struct PyChipData {
    uarch: String,
    tile_types: Vec<Py<PyChipTileType>>,
}

#[pyclass(name = "ChipTileType", get_all, frozen)]
pub(crate) struct PyChipTileType {
    name: String,
    bels: Vec<Py<PyChipBel>>,
    wires: Vec<Py<PyChipWire>>,
    pips: Vec<Py<PyChipPip>>,
}

#[pyclass(name = "ChipBel", get_all, frozen)]
pub(crate) struct PyChipBel {
    name: String,
    bel_type: String,
    /// The number of the site, with a meaning of the micro-architecture.
    site: i32,
    pins: Vec<Py<PyChipBelPin>>,
}

#[pyclass(name = "ChipBelPin", get_all, frozen)]
pub(crate) struct PyChipBelPin {
    name: String,
    wire: i32,
    is_output: bool,
}

/// `flags` has a meaning of the micro-architecture.
#[pyclass(name = "ChipWire", get_all, frozen)]
pub(crate) struct PyChipWire {
    name: String,
    wire_type: String,
    flags: i32,
}

/// `flags` and `extra` have a meaning of the micro-architecture.
#[pyclass(name = "ChipPip", get_all, frozen)]
pub(crate) struct PyChipPip {
    source: i32,
    destination: i32,
    flags: u32,
    extra: Vec<i32>,
}

fn tile_type(
    py: Python<'_>,
    chip: &ChipDb,
    data: &TileTypePod,
    pip_words: u16,
) -> PyResult<Py<PyChipTileType>> {
    let name = |constid: i32| chip.constid_str(constid).unwrap_or_default().to_owned();
    let bels = data.bels.get().iter().map(|data| bel(py, chip, data));
    let wires = data.wires.get().iter().map(|wire| {
        let wire = PyChipWire {
            name: name(wire.name),
            wire_type: name(wire.wire_type),
            flags: wire.flags,
        };
        Py::new(py, wire)
    });
    let pips = data.pips.get().iter().map(|pip| {
        let extra = chip.extra_words("pip.extra_data", &pip.extra_data, pip_words);
        let pip = PyChipPip {
            source: pip.src_wire,
            destination: pip.dst_wire,
            flags: pip.flags,
            extra: extra.map_err(|error| database_error(&error))?,
        };
        Py::new(py, pip)
    });
    let tile_type = PyChipTileType {
        name: name(data.type_name),
        bels: bels.collect::<PyResult<_>>()?,
        wires: wires.collect::<PyResult<_>>()?,
        pips: pips.collect::<PyResult<_>>()?,
    };
    Py::new(py, tile_type)
}

fn bel(py: Python<'_>, chip: &ChipDb, data: &BelDataPod) -> PyResult<Py<PyChipBel>> {
    let name = |constid: i32| chip.constid_str(constid).unwrap_or_default().to_owned();
    let pins = data.pins.get().iter().map(|pin| {
        let pin = PyChipBelPin {
            name: name(pin.name()),
            wire: pin.wire(),
            is_output: pin.dir == PortType::Out as i32,
        };
        Py::new(py, pin)
    });
    let bel = PyChipBel {
        name: name(data.name),
        bel_type: name(data.bel_type()),
        site: data.site,
        pins: pins.collect::<PyResult<_>>()?,
    };
    Py::new(py, bel)
}

fn read_lut_type(source: &Bound<'_, PyAny>) -> PyResult<LutType> {
    Ok(LutType {
        bel_type: field!(source, "bel_type")?,
        inputs: field!(source, "inputs")?,
        output: field!(source, "output")?,
        lower_output: field!(source, "lower_output")?,
        table: field!(source, "table")?,
        write_port: field!(source, "write_port")?,
        write_data: field!(source, "write_data")?,
        mode_attributes: field!(source, "mode_attributes")?,
    })
}

fn read_tile_type(source: &Bound<'_, PyAny>) -> PyResult<TileType> {
    Ok(TileType {
        chip_type: field!(source, "chip_type")?,
        sites: read_all(&field!(source, "sites")?, read_site)?,
        lut_inputs: field!(source, "lut_inputs")?,
        blocked_pips: field!(source, "blocked_pips")?,
    })
}

fn read_site(source: &Bound<'_, PyAny>) -> PyResult<Site> {
    Ok(Site {
        wires: field!(source, "wires")?,
        variants: read_all(&field!(source, "variants")?, read_variant)?,
    })
}

fn read_variant(source: &Bound<'_, PyAny>) -> PyResult<Variant> {
    Ok(Variant {
        bels: field!(source, "bels")?,
        pips: field!(source, "pips")?,
    })
}
