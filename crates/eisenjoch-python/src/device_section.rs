//! The Python conversions of the device section of `eisenjoch.chipdb`.

use eisenjoch::chipdb::{compiled_constids, with_fabulous_device_section};
use himbaechel_chipdb::chipdb::{BelDataPod, ChipDb, ChipDbError, RawRecords, TileTypePod};
use himbaechel_chipdb::device_section::{
    with_device_section, ConfiguredCell, Contexts, DeviceSection, LogicCell, LutType, OptionalPin,
    PipChains, RegisterCell, Site, TableCell, TileType, Variant,
};
use himbaechel_chipdb::netlist::PortType;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyMapping};

use crate::conversions::{database_error, field, python_bytes, read_all};

/// The bytes of a chip database with a device section.
#[pyfunction]
#[pyo3(signature = (chip_data, *, section))]
pub(crate) fn add_device_section<'py>(
    chip_data: &Bound<'py, PyBytes>,
    section: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyBytes>> {
    let py = chip_data.py();
    let contexts: Option<Bound<'_, PyAny>> = field!(section, "contexts")?;
    let section = DeviceSection {
        luts: read_all(&field!(section, "luts")?, read_lut_type)?,
        logic_cells: read_all(&field!(section, "logic_cells")?, read_logic_cell)?,
        clock_buffers: field!(section, "clock_buffers")?,
        sparse_switches: field!(section, "sparse_switches")?,
        contexts: contexts.as_ref().map(read_contexts).transpose()?,
        tile_types: read_all(&field!(section, "tile_types")?, read_tile_type)?,
    };
    let chip_data = chip_data.as_bytes();
    let described = py.detach(|| with_device_section(&open(chip_data)?, &section));
    python_bytes(py, described)
}

/// The bytes of a chip database of FABulous with the device section that Eisenjoch needs.
#[pyfunction]
pub(crate) fn add_fabulous_device_section<'py>(
    chip_data: &Bound<'py, PyBytes>,
) -> PyResult<Bound<'py, PyBytes>> {
    let py = chip_data.py();
    let chip_data = chip_data.as_bytes();
    python_bytes(py, py.detach(|| with_fabulous_device_section(chip_data)))
}

/// How many words of the extra data of the chip and of each BEL and PIP to read.
#[derive(Clone, Copy)]
struct ExtraWords {
    chip: u16,
    bel: u16,
    pip: u16,
}

/// The tile types of a chip database, with the given number of words of the extra data.
#[pyfunction]
#[pyo3(signature = (chip_data, *, chip_words, bel_words, pip_words))]
pub(crate) fn read_chip_data(
    chip_data: &Bound<'_, PyBytes>,
    chip_words: u16,
    bel_words: u16,
    pip_words: u16,
) -> PyResult<PyChipData> {
    let py = chip_data.py();
    let chip = open(chip_data.as_bytes()).map_err(|error| database_error(&error))?;
    let words = ExtraWords {
        chip: chip_words,
        bel: bel_words,
        pip: pip_words,
    };
    let tile_types = (0..chip.num_tile_types())
        .map(|index| tile_type(py, &chip, chip.tile_type_by_index(index as i32), words))
        .collect::<PyResult<_>>()?;
    let extra = chip.extra_words(
        "chip.extra_data",
        &chip.chip_info_tail().extra_data,
        words.chip,
    );
    Ok(PyChipData {
        extra: extra.map_err(|error| database_error(&error))?,
        uarch: chip.uarch().to_owned(),
        tile_types,
    })
}

fn open(chip_data: &[u8]) -> Result<ChipDb, ChipDbError> {
    ChipDb::from_bytes_with_uarch_constids(chip_data, compiled_constids)
}

/// What a chip database says about its tile types. An index refers to a list of the tile type, and
/// `extra` has a meaning of the micro-architecture.
#[pyclass(name = "ChipData", get_all, frozen)]
pub(crate) struct PyChipData {
    extra: Vec<i32>,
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
    z: i32,
    /// The number of the site, with a meaning of the micro-architecture.
    site: i32,
    /// With a meaning of the micro-architecture.
    extra: Vec<i32>,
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
    words: ExtraWords,
) -> PyResult<Py<PyChipTileType>> {
    let name = |constid: i32| chip.constid_str(constid).unwrap_or_default().to_owned();
    let bels = data
        .bels
        .get()
        .iter()
        .map(|data| bel(py, chip, data, words.bel));
    let wires = data.wires.get().iter().map(|wire| {
        let wire = PyChipWire {
            name: name(wire.name),
            wire_type: name(wire.wire_type),
            flags: wire.flags,
        };
        Py::new(py, wire)
    });
    let pips = data.pips.get().iter().map(|pip| {
        let extra = chip.extra_words("pip.extra_data", &pip.extra_data, words.pip);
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

fn bel(py: Python<'_>, chip: &ChipDb, data: &BelDataPod, words: u16) -> PyResult<Py<PyChipBel>> {
    let name = |constid: i32| chip.constid_str(constid).unwrap_or_default().to_owned();
    let pins = data.pins.get().iter().map(|pin| {
        let pin = PyChipBelPin {
            name: name(pin.name()),
            wire: pin.wire(),
            is_output: pin.dir == PortType::Out as i32,
        };
        Py::new(py, pin)
    });
    let extra = chip.extra_words("bel.extra_data", &data.extra_data, words);
    let bel = PyChipBel {
        name: name(data.name),
        bel_type: name(data.bel_type()),
        z: data.z.into(),
        site: data.site,
        extra: extra.map_err(|error| database_error(&error))?,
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

fn read_contexts(source: &Bound<'_, PyAny>) -> PyResult<Contexts> {
    Ok(Contexts {
        count: field!(source, "count")?,
        crossing_wire_type: field!(source, "crossing_wire_type")?,
    })
}

fn read_logic_cell(source: &Bound<'_, PyAny>) -> PyResult<LogicCell> {
    Ok(LogicCell {
        bel_type: field!(source, "bel_type")?,
        table: field!(source, "table")?,
        inputs: field!(source, "inputs")?,
        output: field!(source, "output")?,
        register: field!(source, "register")?,
        optional_pins: read_all(&field!(source, "optional_pins")?, read_optional_pin)?,
        timing_suffixes: read_pairs(&field!(source, "timing_suffixes")?)?,
        tables: read_all(&field!(source, "tables")?, read_table_cell)?,
        registers: read_all(&field!(source, "registers")?, read_register_cell)?,
        configured: read_all(&field!(source, "configured")?, read_configured_cell)?,
        reserved_prefix: field!(source, "reserved_prefix")?,
    })
}

fn read_optional_pin(source: &Bound<'_, PyAny>) -> PyResult<OptionalPin> {
    Ok(OptionalPin {
        pin: field!(source, "pin")?,
        parameter: field!(source, "parameter")?,
        set: field!(source, "set")?,
        output: field!(source, "output")?,
    })
}

fn read_table_cell(source: &Bound<'_, PyAny>) -> PyResult<TableCell> {
    Ok(TableCell {
        cell_type: field!(source, "cell_type")?,
        inputs: field!(source, "inputs")?,
        settings: read_pairs(&field!(source, "settings")?)?,
        parameters: read_pairs(&field!(source, "parameters")?)?,
    })
}

fn read_register_cell(source: &Bound<'_, PyAny>) -> PyResult<RegisterCell> {
    Ok(RegisterCell {
        cell_type: field!(source, "cell_type")?,
        data: field!(source, "data")?,
        ports: read_pairs(&field!(source, "ports")?)?,
        ties: read_pairs(&field!(source, "ties")?)?,
        settings: read_pairs(&field!(source, "settings")?)?,
    })
}

fn read_configured_cell(source: &Bound<'_, PyAny>) -> PyResult<ConfiguredCell> {
    Ok(ConfiguredCell {
        cell_type: field!(source, "cell_type")?,
        ports: read_pairs(&field!(source, "ports")?)?,
    })
}

/// The items of a Python mapping in its order.
fn read_pairs<'py, T: FromPyObjectOwned<'py>>(
    source: &Bound<'py, PyAny>,
) -> PyResult<Vec<(String, T)>> {
    source.cast::<PyMapping>()?.items()?.extract()
}

fn read_tile_type(source: &Bound<'_, PyAny>) -> PyResult<TileType> {
    Ok(TileType {
        chip_type: field!(source, "chip_type")?,
        sites: read_all(&field!(source, "sites")?, read_site)?,
        lut_inputs: field!(source, "lut_inputs")?,
        blocked_pips: field!(source, "blocked_pips")?,
        chains: PipChains {
            starts: field!(source, "chain_starts")?,
            middles: field!(source, "chain_middles")?,
            ends: field!(source, "chain_ends")?,
        },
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
