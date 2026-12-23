use crate::convert::{Members, field, read_all};
use crate::device::{DeviceDatabaseError, pin_directions, pip_kinds};
use himbaechel_chipdb::fasm_names::{
    Bit, Constant, FasmNames, Feature, Lut, LutOutput, Pin, PinDirection, Pip, PipKind, Setting,
    SettingKind, Site, Tile, TileType, with_fasm_names,
};
use indexmap::IndexMap;
use pyo3::exceptions::PyTypeError;
use pyo3::intern;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyMapping};
use std::hash::Hash;

/// The bytes of a chip database with FASM names.
#[pyfunction]
#[pyo3(signature = (chip_data, *, names))]
pub fn add_fasm_names<'py>(
    chip_data: &Bound<'py, PyBytes>,
    names: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyBytes>> {
    let py = chip_data.py();
    let names = NameTypes::load(py)?.names(names)?;
    let chip_data = chip_data.as_bytes();
    let named = py.detach(|| with_fasm_names(chip_data, &names));
    match named {
        Ok(bytes) => Ok(PyBytes::new(py, &bytes)),
        Err(error) => Err(DeviceDatabaseError::new_err(error.to_string())),
    }
}

struct NameTypes<'py> {
    kinds: Members<PipKind>,
    directions: Members<PinDirection>,
    constants: Members<Constant>,
    word: Bound<'py, PyAny>,
}

impl<'py> NameTypes<'py> {
    fn load(py: Python<'py>) -> PyResult<Self> {
        let device = py.import(intern!(py, "fasm_toolkit.device"))?;
        Ok(Self {
            kinds: pip_kinds(&device)?,
            directions: pin_directions(&device)?,
            constants: Members::load(
                &device.getattr(intern!(py, "Constant"))?,
                [
                    (Constant::Gnd, intern!(py, "GND")),
                    (Constant::Vcc, intern!(py, "VCC")),
                ],
            )?,
            word: py
                .import(intern!(py, "fasm_toolkit.chipdb"))?
                .getattr(intern!(py, "Word"))?,
        })
    }

    fn names(&self, source: &Bound<'py, PyAny>) -> PyResult<FasmNames> {
        Ok(FasmNames {
            known_ids: field!(source, "known_ids")?,
            parts: field!(source, "parts")?,
            tile_types: read_mapping(&field!(source, "tile_types")?, |tile_type| {
                self.tile_type(tile_type)
            })?,
            tiles: read_mapping(&field!(source, "tiles")?, read_tile)?,
        })
    }

    fn tile_type(&self, source: &Bound<'py, PyAny>) -> PyResult<TileType> {
        Ok(TileType {
            chip_type: field!(source, "chip_type")?,
            pips: read_mapping(&field!(source, "pips")?, |pip| {
                (!pip.is_none()).then(|| self.pip(pip)).transpose()
            })?,
            sites: read_all(&field!(source, "sites")?, |site| self.site(site))?,
            features: read_all(&field!(source, "features")?, read_feature)?,
        })
    }

    fn pip(&self, source: &Bound<'py, PyAny>) -> PyResult<Pip> {
        Ok(Pip {
            kind: read_member(&self.kinds, "PipKind", &field!(source, "kind")?)?,
            feature: field!(source, "feature")?,
            needs: field!(source, "needs")?,
            through: field!(source, "through")?,
            needs_other_tiles: field!(source, "needs_other_tiles")?,
        })
    }

    fn site(&self, source: &Bound<'py, PyAny>) -> PyResult<Site> {
        Ok(Site {
            site_type: field!(source, "site_type")?,
            prefix: field!(source, "prefix")?,
            pins: read_all(&field!(source, "pins")?, |pin| self.pin(pin))?,
            luts: read_all(&field!(source, "luts")?, read_lut)?,
            settings: read_all(&field!(source, "settings")?, |setting| {
                self.setting(setting)
            })?,
        })
    }

    fn setting(&self, source: &Bound<'py, PyAny>) -> PyResult<Setting> {
        let value: Bound<'py, PyAny> = field!(source, "value")?;
        Ok(Setting {
            name: field!(source, "name")?,
            value: if value.is_instance(&self.word)? {
                SettingKind::Word(field!(&value, "feature")?)
            } else {
                let options = read_mapping(&value, |features| features.extract())?;
                SettingKind::Options(options.into_iter().collect())
            },
        })
    }

    fn pin(&self, source: &Bound<'py, PyAny>) -> PyResult<Pin> {
        let constant: Option<Bound<'py, PyAny>> = field!(source, "constant")?;
        Ok(Pin {
            name: field!(source, "name")?,
            wire: field!(source, "wire")?,
            direction: read_member(
                &self.directions,
                "PinDirection",
                &field!(source, "direction")?,
            )?,
            constant: constant
                .map(|constant| read_member(&self.constants, "Constant", &constant))
                .transpose()?,
        })
    }
}

fn read_tile(source: &Bound<'_, PyAny>) -> PyResult<Tile> {
    Ok(Tile {
        name: field!(source, "name")?,
        tile_type: field!(source, "tile_type")?,
        sites: field!(source, "sites")?,
    })
}

fn read_lut(source: &Bound<'_, PyAny>) -> PyResult<Lut> {
    Ok(Lut {
        name: field!(source, "name")?,
        init: field!(source, "init")?,
        outputs: read_all(&field!(source, "outputs")?, read_lut_output)?,
    })
}

fn read_lut_output(source: &Bound<'_, PyAny>) -> PyResult<LutOutput> {
    Ok(LutOutput {
        name: field!(source, "name")?,
        inputs: field!(source, "inputs")?,
        first_bit: field!(source, "first_bit")?,
    })
}

fn read_feature(source: &Bound<'_, PyAny>) -> PyResult<Feature> {
    Ok(Feature {
        name: field!(source, "name")?,
        width: field!(source, "width")?,
        bits: read_all(&field!(source, "bits")?, read_bit)?,
    })
}

fn read_bit(source: &Bound<'_, PyAny>) -> PyResult<Bit> {
    Ok(Bit {
        address: field!(source, "address")?,
        number: field!(source, "number")?,
        value: field!(source, "value")?,
    })
}

fn read_member<T: Copy + PartialEq>(
    members: &Members<T>,
    enum_name: &str,
    source: &Bound<'_, PyAny>,
) -> PyResult<T> {
    match members.find(source) {
        Some(value) => Ok(value),
        None => Err(PyTypeError::new_err(format!(
            "{} is not a {enum_name}. Use a member of that enum.",
            source.repr()?
        ))),
    }
}

fn read_mapping<'py, K, V>(
    source: &Bound<'py, PyAny>,
    read: impl Fn(&Bound<'py, PyAny>) -> PyResult<V>,
) -> PyResult<IndexMap<K, V>>
where
    K: Hash + Eq + for<'a> FromPyObject<'a, 'py, Error = PyErr>,
{
    let items = source.cast::<PyMapping>()?.items()?;
    items
        .iter()
        .map(|item| {
            let (key, value): (Bound<'_, PyAny>, Bound<'_, PyAny>) = item.extract()?;
            Ok((key.extract()?, read(&value)?))
        })
        .collect()
}
