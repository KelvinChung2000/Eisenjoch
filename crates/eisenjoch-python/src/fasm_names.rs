//! The Python conversions of `eisenjoch.chipdb`.

use himbaechel_chipdb::fasm_names::{
    self, with_fasm_names, with_fasm_names_file, Bit, Constant, FasmNames, Feature, Lut, LutOutput,
    Pin, PinDirection, Pip, PipKind, Setting, SettingKind, Site, Tile, TileType,
};
use indexmap::IndexMap;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyMapping, PyString};
use std::hash::Hash;

pyo3::import_exception!(eisenjoch.chipdb, DeviceDatabaseError);

/// The attribute of a Python object, as the type that its place needs.
macro_rules! field {
    ($source:expr, $name:literal) => {
        read_field($source, pyo3::intern!($source.py(), $name))
    };
}

/// The bytes of a chip database with FASM names.
#[pyfunction]
#[pyo3(signature = (chip_data, *, names))]
pub(crate) fn add_fasm_names<'py>(
    chip_data: &Bound<'py, PyBytes>,
    names: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyBytes>> {
    let py = chip_data.py();
    let names = NameTypes::load(py)?.names(names)?;
    let chip_data = chip_data.as_bytes();
    let named = py.detach(|| with_fasm_names(chip_data, &names));
    python_bytes(py, named)
}

/// The bytes of a chip database with the FASM names of a names file.
#[pyfunction]
#[pyo3(signature = (chip_data, *, file))]
pub(crate) fn add_fasm_names_file<'py>(
    chip_data: &Bound<'py, PyBytes>,
    file: &str,
) -> PyResult<Bound<'py, PyBytes>> {
    let py = chip_data.py();
    let chip_data = chip_data.as_bytes();
    let named = py.detach(|| with_fasm_names_file(chip_data, file));
    python_bytes(py, named)
}

fn python_bytes(
    py: Python<'_>,
    named: Result<Vec<u8>, impl std::error::Error>,
) -> PyResult<Bound<'_, PyBytes>> {
    named
        .map(|bytes| PyBytes::new(py, &bytes))
        .map_err(|error| DeviceDatabaseError::new_err(error.to_string()))
}

#[derive(IntoPyObject)]
pub(crate) enum SettingValue {
    Word(String),
    Options(Vec<(String, Vec<String>)>),
}

/// The name and value of each setting of a site.
#[pyfunction]
pub(crate) fn site_settings(
    prefix: &str,
    features: &Bound<'_, PyAny>,
) -> PyResult<Vec<(String, SettingValue)>> {
    let settings = fasm_names::site_settings(prefix, &read_all(features, read_feature)?);
    Ok(settings
        .into_iter()
        .map(|setting| {
            let value = match setting.value {
                SettingKind::Word(feature) => SettingValue::Word(feature),
                SettingKind::Options(options) => SettingValue::Options(options),
            };
            (setting.name, value)
        })
        .collect())
}

struct NameTypes<'py> {
    kinds: Members<'py, PipKind>,
    directions: Members<'py, PinDirection>,
    constants: Members<'py, Constant>,
    word: Bound<'py, PyAny>,
}

impl<'py> NameTypes<'py> {
    fn load(py: Python<'py>) -> PyResult<Self> {
        let chipdb = py.import("eisenjoch.chipdb")?;
        Ok(Self {
            kinds: Members::load(
                &chipdb,
                "PipKind",
                [
                    ("PROGRAMMABLE", PipKind::Programmable),
                    ("ALWAYS", PipKind::Always),
                    ("DEFAULT", PipKind::Default),
                    ("HINT", PipKind::Hint),
                    ("UNDOCUMENTED", PipKind::Undocumented),
                ],
            )?,
            directions: Members::load(
                &chipdb,
                "PinDirection",
                [
                    ("INPUT", PinDirection::Input),
                    ("OUTPUT", PinDirection::Output),
                ],
            )?,
            constants: Members::load(
                &chipdb,
                "Constant",
                [("GND", Constant::Gnd), ("VCC", Constant::Vcc)],
            )?,
            word: chipdb.getattr("Word")?,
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
            kind: self.kinds.read(&field!(source, "kind")?)?,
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
            direction: self.directions.read(&field!(source, "direction")?)?,
            constant: constant
                .map(|constant| self.constants.read(&constant))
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

/// The members of a Python enum, each with the Rust value for it.
struct Members<'py, T> {
    enum_name: &'static str,
    members: Vec<(Bound<'py, PyAny>, T)>,
}

impl<'py, T: Copy> Members<'py, T> {
    fn load<const N: usize>(
        module: &Bound<'py, PyModule>,
        enum_name: &'static str,
        members: [(&str, T); N],
    ) -> PyResult<Self> {
        let class = module.getattr(enum_name)?;
        let members = members
            .into_iter()
            .map(|(name, value)| Ok((class.getattr(name)?, value)))
            .collect::<PyResult<_>>()?;
        Ok(Self { enum_name, members })
    }

    fn read(&self, source: &Bound<'py, PyAny>) -> PyResult<T> {
        let found = self.members.iter().find(|(member, _)| member.is(source));
        match found {
            Some(&(_, value)) => Ok(value),
            None => Err(PyTypeError::new_err(format!(
                "{} is not a {}. Use a member of that enum.",
                source.repr()?,
                self.enum_name
            ))),
        }
    }
}

fn read_field<'py, T: FromPyObjectOwned<'py>>(
    source: &Bound<'py, PyAny>,
    name: &Bound<'py, PyString>,
) -> PyResult<T> {
    source.getattr(name)?.extract().map_err(Into::into)
}

fn read_all<'py, T>(
    items: &Bound<'py, PyAny>,
    read: impl Fn(&Bound<'py, PyAny>) -> PyResult<T>,
) -> PyResult<Vec<T>> {
    items.try_iter()?.map(|item| read(&item?)).collect()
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
