use crate::device::DeviceDatabaseError;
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
    kinds: [(PipKind, Bound<'py, PyAny>); 5],
    directions: [(PinDirection, Bound<'py, PyAny>); 2],
    constants: [(Constant, Bound<'py, PyAny>); 2],
    word: Bound<'py, PyAny>,
}

impl<'py> NameTypes<'py> {
    fn load(py: Python<'py>) -> PyResult<Self> {
        let device = py.import(intern!(py, "fasm_toolkit.device"))?;
        let kind = device.getattr(intern!(py, "PipKind"))?;
        let direction = device.getattr(intern!(py, "PinDirection"))?;
        let constant = device.getattr(intern!(py, "Constant"))?;
        Ok(Self {
            kinds: [
                (PipKind::Programmable, kind.getattr("PROGRAMMABLE")?),
                (PipKind::Always, kind.getattr("ALWAYS")?),
                (PipKind::Default, kind.getattr("DEFAULT")?),
                (PipKind::Hint, kind.getattr("HINT")?),
                (PipKind::Undocumented, kind.getattr("UNDOCUMENTED")?),
            ],
            directions: [
                (PinDirection::Input, direction.getattr("INPUT")?),
                (PinDirection::Output, direction.getattr("OUTPUT")?),
            ],
            constants: [
                (Constant::Gnd, constant.getattr("GND")?),
                (Constant::Vcc, constant.getattr("VCC")?),
            ],
            word: py
                .import(intern!(py, "fasm_toolkit.chipdb"))?
                .getattr(intern!(py, "Word"))?,
        })
    }

    fn names(&self, source: &Bound<'py, PyAny>) -> PyResult<FasmNames> {
        let py = source.py();
        Ok(FasmNames {
            known_ids: source.getattr(intern!(py, "known_ids"))?.extract()?,
            parts: source.getattr(intern!(py, "parts"))?.extract()?,
            tile_types: read_mapping(&source.getattr(intern!(py, "tile_types"))?, |tile_type| {
                self.tile_type(tile_type)
            })?,
            tiles: read_mapping(&source.getattr(intern!(py, "tiles"))?, read_tile)?,
        })
    }

    fn tile_type(&self, source: &Bound<'py, PyAny>) -> PyResult<TileType> {
        let py = source.py();
        Ok(TileType {
            chip_type: source.getattr(intern!(py, "chip_type"))?.extract()?,
            pips: read_mapping(&source.getattr(intern!(py, "pips"))?, |pip| {
                (!pip.is_none()).then(|| self.pip(pip)).transpose()
            })?,
            sites: read_sequence(&source.getattr(intern!(py, "sites"))?, |site| {
                self.site(site)
            })?,
            features: read_sequence(&source.getattr(intern!(py, "features"))?, read_feature)?,
        })
    }

    fn pip(&self, source: &Bound<'py, PyAny>) -> PyResult<Pip> {
        let py = source.py();
        Ok(Pip {
            kind: read_member(&self.kinds, &source.getattr(intern!(py, "kind"))?)?,
            feature: source.getattr(intern!(py, "feature"))?.extract()?,
            needs: source.getattr(intern!(py, "needs"))?.extract()?,
            through: source.getattr(intern!(py, "through"))?.extract()?,
            needs_other_tiles: source
                .getattr(intern!(py, "needs_other_tiles"))?
                .extract()?,
        })
    }

    fn site(&self, source: &Bound<'py, PyAny>) -> PyResult<Site> {
        let py = source.py();
        Ok(Site {
            site_type: source.getattr(intern!(py, "site_type"))?.extract()?,
            prefix: source.getattr(intern!(py, "prefix"))?.extract()?,
            pins: read_sequence(&source.getattr(intern!(py, "pins"))?, |pin| self.pin(pin))?,
            luts: read_sequence(&source.getattr(intern!(py, "luts"))?, read_lut)?,
            settings: read_sequence(&source.getattr(intern!(py, "settings"))?, |setting| {
                self.setting(setting)
            })?,
        })
    }

    fn setting(&self, source: &Bound<'py, PyAny>) -> PyResult<Setting> {
        let py = source.py();
        let value = source.getattr(intern!(py, "value"))?;
        Ok(Setting {
            name: source.getattr(intern!(py, "name"))?.extract()?,
            value: if value.is_instance(&self.word)? {
                SettingKind::Word(value.getattr(intern!(py, "feature"))?.extract()?)
            } else {
                let options = read_mapping(&value, |features| features.extract())?;
                SettingKind::Options(options.into_iter().collect())
            },
        })
    }

    fn pin(&self, source: &Bound<'py, PyAny>) -> PyResult<Pin> {
        let py = source.py();
        let constant = source.getattr(intern!(py, "constant"))?;
        Ok(Pin {
            name: source.getattr(intern!(py, "name"))?.extract()?,
            wire: source.getattr(intern!(py, "wire"))?.extract()?,
            direction: read_member(&self.directions, &source.getattr(intern!(py, "direction"))?)?,
            constant: (!constant.is_none())
                .then(|| read_member(&self.constants, &constant))
                .transpose()?,
        })
    }
}

fn read_tile(source: &Bound<'_, PyAny>) -> PyResult<Tile> {
    let py = source.py();
    Ok(Tile {
        name: source.getattr(intern!(py, "name"))?.extract()?,
        tile_type: source.getattr(intern!(py, "tile_type"))?.extract()?,
        sites: source.getattr(intern!(py, "sites"))?.extract()?,
    })
}

fn read_lut(source: &Bound<'_, PyAny>) -> PyResult<Lut> {
    let py = source.py();
    Ok(Lut {
        name: source.getattr(intern!(py, "name"))?.extract()?,
        init: source.getattr(intern!(py, "init"))?.extract()?,
        outputs: read_sequence(&source.getattr(intern!(py, "outputs"))?, read_lut_output)?,
    })
}

fn read_lut_output(source: &Bound<'_, PyAny>) -> PyResult<LutOutput> {
    let py = source.py();
    Ok(LutOutput {
        name: source.getattr(intern!(py, "name"))?.extract()?,
        inputs: source.getattr(intern!(py, "inputs"))?.extract()?,
        first_bit: source.getattr(intern!(py, "first_bit"))?.extract()?,
    })
}

fn read_feature(source: &Bound<'_, PyAny>) -> PyResult<Feature> {
    let py = source.py();
    Ok(Feature {
        name: source.getattr(intern!(py, "name"))?.extract()?,
        width: source.getattr(intern!(py, "width"))?.extract()?,
        bits: read_sequence(&source.getattr(intern!(py, "bits"))?, read_bit)?,
    })
}

fn read_bit(source: &Bound<'_, PyAny>) -> PyResult<Bit> {
    let py = source.py();
    Ok(Bit {
        address: source.getattr(intern!(py, "address"))?.extract()?,
        number: source.getattr(intern!(py, "number"))?.extract()?,
        value: source.getattr(intern!(py, "value"))?.extract()?,
    })
}

fn read_member<T: Copy>(
    members: &[(T, Bound<'_, PyAny>)],
    source: &Bound<'_, PyAny>,
) -> PyResult<T> {
    match members.iter().find(|(_, member)| member.is(source)) {
        Some((value, _)) => Ok(*value),
        None => {
            let expected = members[0].1.get_type().name()?;
            Err(PyTypeError::new_err(format!(
                "{} is not a {expected}. Use a member of that enum.",
                source.repr()?
            )))
        }
    }
}

fn read_sequence<'py, T>(
    source: &Bound<'py, PyAny>,
    read: impl Fn(&Bound<'py, PyAny>) -> PyResult<T>,
) -> PyResult<Vec<T>> {
    source.try_iter()?.map(|item| read(&item?)).collect()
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
