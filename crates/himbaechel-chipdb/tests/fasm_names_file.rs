use himbaechel_chipdb::chipdb::fabric::{
    Fabric, FabricBel, FabricBelPin, FabricPip, FabricTileType,
};
use himbaechel_chipdb::chipdb::{ChipDb, FormatVersion};
use himbaechel_chipdb::fasm_names::{with_fasm_names_file, FasmNamesFileError};
use himbaechel_chipdb::fasm_section::{Bit, Feature, PipKind, SettingKind};
use himbaechel_chipdb::netlist::PortType;
use rstest::rstest;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn texts(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

/// One `LOGIC` tile with the BEL `A` and the PIPs `F.A` and `A.F`.
fn chip_data(input: PortType) -> Vec<u8> {
    let pin = |name: &str, wire, direction| FabricBelPin {
        name: name.to_owned(),
        wire,
        direction,
    };
    Fabric {
        known_ids: texts(&["CLK"]),
        tile_types: vec![FabricTileType {
            name: "LOGIC".to_owned(),
            wires: texts(&["A", "F"]),
            pips: vec![
                FabricPip {
                    source: 1,
                    destination: 0,
                },
                FabricPip {
                    source: 0,
                    destination: 1,
                },
            ],
            bels: vec![FabricBel {
                name: "A".to_owned(),
                bel_type: "LUT1".to_owned(),
                pins: vec![pin("I0", 0, input), pin("O", 1, PortType::Out)],
                ..FabricBel::default()
            }],
        }],
        grid: vec![vec![0]],
        nodes: vec![],
    }
    .to_bytes(FormatVersion::V6)
}

fn names(chip_data: &[u8]) -> Value {
    json!({
        "version": 1,
        "chipdb_sha256": format!("{:x}", Sha256::digest(chip_data)),
        "known_ids": ["CLK"],
        "parts": ["small"],
        "tile_name": "X{x}Y{y}",
        "site_name": "{tile}.{site}",
        "pip_feature": "{source}.{destination}",
        "tile_types": {
            "LOGIC": {
                "features": {"F.A": "7 !8", "A.F": "", "A.INIT": "3", "A.INIT[1]": "2"},
                "luts": {
                    "A": [{
                        "name": "LUT",
                        "init": "A.INIT",
                        "outputs": [{"name": "O", "inputs": ["I0"], "first_bit": 0}],
                    }],
                },
            },
        },
    })
}

#[test]
fn a_names_file_becomes_the_fasm_section() {
    let chip_data = chip_data(PortType::In);
    let named = with_fasm_names_file(&chip_data, &names(&chip_data).to_string()).unwrap();
    assert!(named.starts_with(&chip_data));

    let chipdb = ChipDb::from_bytes(&named).unwrap();
    let section = chipdb.fasm().unwrap();
    assert_eq!(section.tiles[0].name, "X0Y0");
    assert_eq!(section.tiles[0].sites, ["X0Y0.A"]);

    let logic = &section.tile_types[0];
    let kinds: Vec<_> = logic.pips.iter().flatten().map(|pip| pip.kind).collect();
    assert_eq!(kinds, [PipKind::Programmable, PipKind::Always]);
    let bit = |address, number, value| Bit {
        address,
        number,
        value,
    };
    let feature = |name: &str, width, bits| Feature {
        name: name.to_owned(),
        width,
        bits,
    };
    let mut features = logic.features.clone();
    features.sort_by(|one, other| one.name.cmp(&other.name));
    assert_eq!(
        features,
        [
            feature("A.F", 1, vec![]),
            feature("A.INIT", 2, vec![bit(0, 3, true), bit(1, 2, true)]),
            feature("F.A", 1, vec![bit(0, 7, true), bit(0, 8, false)]),
        ]
    );
    let site = &logic.sites[0];
    assert_eq!(site.luts[0].outputs[0].inputs, ["I0"]);
    let init = site.settings.iter().find(|setting| setting.name == "INIT");
    assert!(matches!(init.unwrap().value, SettingKind::Word(_)));
}

#[test]
fn a_chip_database_with_names_is_rejected() {
    let chip_data = chip_data(PortType::In);
    let file = names(&chip_data).to_string();
    let named = with_fasm_names_file(&chip_data, &file).unwrap();
    let error = with_fasm_names_file(&named, &file).unwrap_err();
    assert!(matches!(error, FasmNamesFileError::OtherChipDb { .. }));
}

#[rstest]
#[case::version("/version", json!(9), "version 9")]
#[case::other_chipdb("/chipdb_sha256", json!("00"), "Use the two files of one export")]
#[case::unknown_field("/tile_types/LOGIC/luts/A/0", json!({"table": 1}), "unknown field `table`")]
#[case::known_ids("/known_ids", json!([]), "expects 1 compiled-in constids")]
#[case::rule("/tile_name", json!("X{x}Y{z}"), "Use only {x} and {y}")]
#[case::bit("/tile_types/LOGIC/features/F.A", json!("7 -8"), "has the bit \"-8\"")]
#[case::address("/tile_types/LOGIC/features", json!({"A.INIT[x]": "1"}), "no number in its brackets")]
#[case::tile_types("/tile_types", json!({}), "has no tile type LOGIC")]
#[case::chip_type(
    "/tile_types",
    json!({"OTHER": {"features": {}, "luts": {}}}),
    "has no tile type LOGIC"
)]
#[case::pip("/pip_feature", json!("{destination}.PIP"), "has no feature A.PIP for its PIP")]
#[case::bel("/tile_types/LOGIC/luts", json!({"B": []}), "has LUTs for BEL B")]
fn a_wrong_names_file_is_rejected(
    #[case] place: &str,
    #[case] value: Value,
    #[case] expected: &str,
) {
    let chip_data = chip_data(PortType::In);
    let mut file = names(&chip_data);
    *file.pointer_mut(place).unwrap() = value;
    let error = with_fasm_names_file(&chip_data, &file.to_string()).unwrap_err();
    assert!(error.to_string().contains(expected), "{error}");
}

#[test]
fn an_inout_pin_is_rejected() {
    let chip_data = chip_data(PortType::InOut);
    let error = with_fasm_names_file(&chip_data, &names(&chip_data).to_string()).unwrap_err();
    assert!(matches!(error, FasmNamesFileError::InOutPin { .. }));
}
