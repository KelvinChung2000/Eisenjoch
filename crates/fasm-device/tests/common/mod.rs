#[allow(
    dead_code,
    reason = "each test program compiles this file, and not every one uses the devices"
)]
pub mod devices;
#[allow(
    dead_code,
    reason = "each test program compiles this file, and not every one uses the grids"
)]
pub mod grid;
#[allow(
    dead_code,
    reason = "each test program compiles this file, and not every one uses the names"
)]
pub mod names;
#[allow(
    dead_code,
    reason = "each test program compiles this file, and not every one has a program"
)]
pub mod program;
#[allow(
    dead_code,
    reason = "each test program compiles this file and uses one of its two fabrics"
)]
pub mod source_first;
#[allow(
    dead_code,
    reason = "each test program compiles this file, and not every one uses its grid"
)]
pub mod two_tile;

use himbaechel_chipdb::chipdb::fabric::{FabricPip, FabricTileType};
use himbaechel_chipdb::fasm_section::{
    Bit, Constant, Feature, Lut, LutOutput, Pin, PinDirection, Pip, PipKind, Setting, SettingKind,
    Site,
};

#[derive(Clone, Copy)]
struct PipRow {
    source: &'static str,
    destination: &'static str,
    fasm: Option<PipFasm>,
}

#[derive(Clone, Copy)]
struct PipFasm {
    kind: PipKind,
    elsewhere: bool,
    through: Option<u32>,
    feature: Option<&'static str>,
    needs: &'static [&'static str],
}

#[derive(Clone, Copy)]
struct FeatureRow {
    name: &'static str,
    width: u32,
    bits: &'static [(u32, u32, bool)],
}

struct PinRow {
    name: &'static str,
    wire: &'static str,
    direction: PinDirection,
    constant: Option<Constant>,
}

const fn pip(source: &'static str, destination: &'static str, fasm: PipFasm) -> PipRow {
    PipRow {
        source,
        destination,
        fasm: Some(fasm),
    }
}

const fn named(kind: PipKind, feature: &'static str) -> PipFasm {
    PipFasm {
        kind,
        elsewhere: false,
        through: None,
        feature: Some(feature),
        needs: &[],
    }
}

const fn unnamed(kind: PipKind) -> PipFasm {
    PipFasm {
        kind,
        elsewhere: false,
        through: None,
        feature: None,
        needs: &[],
    }
}

const fn feature(name: &'static str, width: u32, bits: &'static [(u32, u32, bool)]) -> FeatureRow {
    FeatureRow { name, width, bits }
}

const fn pin(name: &'static str, wire: &'static str, direction: PinDirection) -> PinRow {
    PinRow {
        name,
        wire,
        direction,
        constant: None,
    }
}

fn texts(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

fn position<'n>(names: impl IntoIterator<Item = &'n str>, wanted: &str) -> usize {
    names
        .into_iter()
        .position(|name| name == wanted)
        .unwrap_or_else(|| panic!("the fabric has no {wanted}"))
}

fn chip_tile_type(name: &str, wires: &[&str], pips: &[PipRow]) -> FabricTileType {
    let wire = |name| position(wires.iter().copied(), name);
    FabricTileType {
        name: name.to_owned(),
        wires: texts(wires),
        pips: pips
            .iter()
            .map(|pip| FabricPip {
                source: wire(pip.source),
                destination: wire(pip.destination),
            })
            .collect(),
        bels: vec![],
    }
}

fn feature_index(features: &[FeatureRow], name: &str) -> u32 {
    position(features.iter().map(|feature| feature.name), name) as u32
}

fn fasm_pips(pips: &[PipRow], features: &[FeatureRow]) -> Vec<Option<Pip>> {
    let index = |name| feature_index(features, name);
    pips.iter()
        .map(|pip| {
            pip.fasm.map(|fasm| Pip {
                kind: fasm.kind,
                elsewhere: fasm.elsewhere,
                through: fasm.through,
                feature: fasm.feature.map(index),
                needs: fasm.needs.iter().copied().map(index).collect(),
            })
        })
        .collect()
}

fn fasm_features(rows: &[FeatureRow]) -> Vec<Feature> {
    rows.iter()
        .map(|row| Feature {
            name: row.name.to_owned(),
            width: row.width,
            bits: row
                .bits
                .iter()
                .map(|&(address, number, value)| Bit {
                    address,
                    number,
                    value,
                })
                .collect(),
        })
        .collect()
}

fn site(site_type: &str, prefix: Option<&str>, wires: &[&str], pins: &[PinRow]) -> Site {
    Site {
        site_type: site_type.to_owned(),
        prefix: prefix.map(str::to_owned),
        pins: pins
            .iter()
            .map(|pin| Pin {
                name: pin.name.to_owned(),
                wire: position(wires.iter().copied(), pin.wire) as u32,
                direction: pin.direction,
                constant: pin.constant,
            })
            .collect(),
        luts: vec![],
        settings: vec![],
    }
}

/// An output has a name, its inputs and its first bit.
type OutputRow<'n> = (&'n str, &'n [&'n str], u32);

fn lut(features: &[FeatureRow], name: &str, init: &str, outputs: &[OutputRow]) -> Lut {
    Lut {
        name: name.to_owned(),
        init: feature_index(features, init),
        outputs: outputs
            .iter()
            .map(|&(name, inputs, first_bit)| LutOutput {
                name: name.to_owned(),
                inputs: texts(inputs),
                first_bit,
            })
            .collect(),
    }
}

fn word(features: &[FeatureRow], name: &str, feature: &str) -> Setting {
    Setting {
        name: name.to_owned(),
        value: SettingKind::Word(feature_index(features, feature)),
    }
}

fn options(features: &[FeatureRow], name: &str, options: &[(&str, &[&str])]) -> Setting {
    let options = options.iter().map(|(option, sets)| {
        let sets = sets.iter().map(|name| feature_index(features, name));
        ((*option).to_owned(), sets.collect())
    });
    Setting {
        name: name.to_owned(),
        value: SettingKind::Options(options.collect()),
    }
}
