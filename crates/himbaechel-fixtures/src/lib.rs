//! Small invented fabrics with FASM names, for the tests of crates that read chip databases.

pub mod chain_column;
pub mod devices;
pub mod fixtures;
pub mod grid;
pub mod source_first;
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

const fn unnamed(kind: PipKind) -> PipFasm {
    PipFasm {
        kind,
        elsewhere: false,
        through: None,
        feature: None,
        needs: &[],
    }
}

const fn named(kind: PipKind, feature: &'static str) -> PipFasm {
    PipFasm {
        feature: Some(feature),
        ..unnamed(kind)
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

/// The PIPs of `rows` as a tile type that documents none of them.
fn undocumented_pips(rows: &[PipRow]) -> Vec<Option<Pip>> {
    let undocumented =
        |row: &PipRow| pip(row.source, row.destination, unnamed(PipKind::Undocumented));
    fasm_pips(&rows.iter().map(undocumented).collect::<Vec<_>>(), &[])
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

fn site(site_type: &str, pins: Vec<Pin>) -> Site {
    Site {
        site_type: site_type.to_owned(),
        prefix: None,
        pins,
        luts: vec![],
        settings: vec![],
    }
}

/// An output has a name, its inputs and its first bit.
type OutputRow<'n> = (&'n str, &'n [&'n str], u32);

/// The names that the sites of one tile type refer to.
#[derive(Clone, Copy)]
struct Names<'n> {
    wires: &'n [&'static str],
    features: &'n [FeatureRow],
}

impl Names<'_> {
    fn feature(&self, name: &str) -> u32 {
        feature_index(self.features, name)
    }

    fn pins(&self, rows: &[PinRow]) -> Vec<Pin> {
        rows.iter()
            .map(|pin| Pin {
                name: pin.name.to_owned(),
                wire: position(self.wires.iter().copied(), pin.wire) as u32,
                direction: pin.direction,
                constant: pin.constant,
            })
            .collect()
    }

    fn site(&self, site_type: &str, prefix: &str, pins: &[PinRow]) -> Site {
        Site {
            prefix: Some(prefix.to_owned()),
            ..site(site_type, self.pins(pins))
        }
    }

    fn lut(&self, name: &str, init: &str, outputs: &[OutputRow]) -> Lut {
        Lut {
            name: name.to_owned(),
            init: self.feature(init),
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

    fn word(&self, name: &str, feature: &str) -> Setting {
        Setting {
            name: name.to_owned(),
            value: SettingKind::Word(self.feature(feature)),
        }
    }

    fn options(&self, name: &str, options: &[(&str, &[&str])]) -> Setting {
        let options = options.iter().map(|(option, sets)| {
            let sets = sets.iter().map(|name| self.feature(name));
            ((*option).to_owned(), sets.collect())
        });
        Setting {
            name: name.to_owned(),
            value: SettingKind::Options(options.collect()),
        }
    }

    fn clock_edge(&self) -> Setting {
        let edges: &[(&str, &[&str])] = &[
            ("RISING", &["CLOCK.RISING"]),
            ("FALLING", &["CLOCK.FALLING"]),
        ];
        self.options("CLOCK", edges)
    }

    /// A site that has a setting with two features, and a path that is no LUT.
    fn mix(&self, prefix: &str) -> Site {
        let [init, low, high] = ["INIT", "L0", "L1"].map(|name| format!("{prefix}.{name}"));
        let halves: &[OutputRow] = &[("LOW", &["I0", "I1"], 0), ("HIGH", &["I1", "I0"], 4)];
        let pins = [
            pin("I", "TAP", PinDirection::Input),
            pin("O", "TAP_OUT", PinDirection::Output),
            pin("I0", "MIX_I0", PinDirection::Input),
            pin("I1", "MIX_I1", PinDirection::Input),
        ];
        Site {
            luts: vec![self.lut("TABLE", &init, halves)],
            settings: vec![
                self.clock_edge(),
                self.word("TABLE", &init),
                self.options("LEVEL", &[("1.0", &[]), ("1.8", &[&low, &high])]),
            ],
            ..self.site("MIX", prefix, &pins)
        }
    }

    /// A site with several settings on one feature.
    fn pad(&self, prefix: &str) -> Site {
        let [fast, slow, keeper] =
            ["FAST", "SLOW", "KEEPER"].map(|name| format!("{prefix}.{name}"));
        let pins = [
            pin("D", "MEET", PinDirection::Input),
            pin("Z", "PAD_OUT", PinDirection::Output),
        ];
        Site {
            settings: vec![
                self.clock_edge(),
                self.options("SPEED", &[("FAST", &[&fast]), ("SLOW", &[&slow])]),
                self.options("PULL", &[("KEEPER", &[&keeper])]),
                self.options("HOLD", &[("ON", &[&keeper]), ("false", &[])]),
                self.options("in", &[("ON", &[&keeper])]),
            ],
            ..self.site("PAD", prefix, &pins)
        }
    }
}
