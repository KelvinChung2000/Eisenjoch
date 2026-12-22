pub mod source_first;
pub mod two_tile;

use himbaechel_chipdb::chipdb::fabric::{FabricPip, FabricTileType};
use himbaechel_chipdb::fasm_section::{
    Bit, Constant, Feature, Pin, PinDirection, Pip, PipKind, Site,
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

fn fasm_pips(pips: &[PipRow], features: &[FeatureRow]) -> Vec<Option<Pip>> {
    let index = |name| position(features.iter().map(|feature| feature.name), name) as u32;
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
    }
}
