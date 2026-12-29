use himbaechel_chipdb::chipdb::fabric::{Fabric, FabricPip, FabricTileType};
use himbaechel_chipdb::chipdb::{ChipDbError, FormatVersion};
use himbaechel_chipdb::fasm_section::{self, FasmSection, with_fasm_section};
use himbaechel_device::{
    Constant, Device, DeviceError, FeatureBits, LoadError, Lut, LutOutput, NameKind, NodeId, PipId,
    PipKind, Setting, SettingKind, SiteId, Target, WireId, is_name, is_pin_name, is_site_name,
    is_wire_name,
};
use rstest::rstest;
use std::path::Path;

use himbaechel_fixtures::devices::{device, source_first_device};

fn pip(device: &Device, (tile, source): (&str, &str), destination: &str) -> PipId {
    device
        .pip(
            wire(device, (tile, source)),
            wire(device, (tile, destination)),
        )
        .expect("the device has the PIP")
}

fn wire(device: &Device, (tile, wire): (&str, &str)) -> WireId {
    let tile = device.tile(tile).expect("the device has the tile");
    device.wire(tile, wire).expect("the tile has the wire")
}

fn node(device: &Device, place: (&str, &str)) -> NodeId {
    device.node(wire(device, place))
}

fn bits(name: &str, low: u32, width: u64) -> FeatureBits<'_> {
    FeatureBits { name, low, width }
}

#[rstest]
#[case::name("X1Y2", true, true)]
#[case::underscore("CLK_IN", true, true)]
#[case::dots("X1Y2.A.FF", false, true)]
#[case::empty("", false, false)]
#[case::digit_first("0A", false, false)]
#[case::digit_after_a_dot("X1Y2.0", false, false)]
#[case::dot_last("X1Y2.", false, false)]
#[case::dollar("$UserCLK", false, false)]
#[case::space("A B", false, false)]
#[case::space_last("A ", false, false)]
#[case::line_end("A\n", false, false)]
#[case::not_ascii("\u{c4}", false, false)]
fn names_that_a_chip_database_can_have(
    #[case] text: &str,
    #[case] name: bool,
    #[case] site_name: bool,
) {
    assert_eq!((is_name(text), is_site_name(text)), (name, site_name));
}

#[rstest]
#[case::no_index("I0", true, true)]
#[case::index("reg_in[0]", true, true)]
#[case::two_indices("ram[3][12]", true, true)]
#[case::dots("c0.data_in1[31]", false, true)]
#[case::index_before_a_dot("c[0].out", false, true)]
#[case::empty("", false, false)]
#[case::empty_index("I[]", false, false)]
#[case::range("I[1:0]", false, false)]
#[case::open_index("I[0", false, false)]
#[case::text_after_an_index("I[0]a", false, false)]
#[case::index_alone("[0]", false, false)]
fn names_that_pins_and_wires_can_have(
    #[case] text: &str,
    #[case] pin_name: bool,
    #[case] wire_name: bool,
) {
    assert_eq!(
        (is_pin_name(text), is_wire_name(text)),
        (pin_name, wire_name)
    );
}

#[rstest]
#[case(device, ("INT_X0Y0", "A"), "B", PipKind::Programmable)]
#[case(device, ("INT_X0Y0", "LONG0"), "LONG1", PipKind::Programmable)]
#[case(device, ("INT_X0Y0", "LONG1"), "LONG0", PipKind::Programmable)]
#[case(device, ("INT_X0Y0", "B"), "C", PipKind::Always)]
#[case(device, ("INT_X0Y0", "VCC"), "B", PipKind::Default)]
#[case(device, ("INT_X0Y0", "A"), "C", PipKind::Hint)]
#[case(source_first_device, ("X1Y0", "IN"), "I3", PipKind::Programmable)]
fn pip_feature_resolves_to_the_same_pip(
    #[case] device: fn(FormatVersion) -> Device,
    #[case] source: (&str, &str),
    #[case] destination: &str,
    #[case] kind: PipKind,
    #[values(FormatVersion::V6, FormatVersion::V8, FormatVersion::V9)] version: FormatVersion,
) {
    let device = device(version);
    let pip = pip(&device, source, destination);
    assert_eq!(device.kind(pip), kind);
    let configuration = device.configuration(pip).unwrap();
    assert_eq!(
        device.resolve(bits(&configuration[0], 0, 1)).unwrap(),
        Target::Pip(pip)
    );
}

#[rstest]
fn undocumented_pip_has_no_configuration(
    device: Device,
    #[values("INT_X0Y0", "HALF_X0Y1")] tile: &str,
) {
    let pip = pip(&device, (tile, "VCC"), "C");
    assert_eq!(device.kind(pip), PipKind::Undocumented);
    assert_eq!(
        device.configuration(pip).unwrap_err().to_string(),
        format!("the database has no feature for PIP {tile}/VCC -> C")
    );
}

#[rstest]
#[case::site_setting(
    device(FormatVersion::V6),
    bits("INT_X0Y0.BUFHCE.BUFHCE_X1Y1.IN_USE", 0, 1)
)]
#[case::other_tile_type(device(FormatVersion::V6), bits("HALF_X0Y1.FF.ZINI", 0, 1))]
#[case::needed_by_a_named_pip(source_first_device(FormatVersion::V6), bits("X0Y0.OUT.DRIVE", 0, 1))]
#[case::highest_bit(source_first_device(FormatVersion::V6), bits("X0Y0.A.INIT", 0, 16))]
fn feature_that_names_no_pip_resolves_to_its_tile(
    #[case] device: Device,
    #[case] feature: FeatureBits<'_>,
) {
    let (tile, name) = feature.name.split_once('.').unwrap();
    assert_eq!(
        device.resolve(feature).unwrap(),
        Target::TileFeature {
            tile: device.tile(tile).unwrap(),
            name: name.to_owned(),
        }
    );
}

#[rstest]
#[case::tile(bits("INT_X9Y9.FF.ZINI", 0, 1), "the device has no tile 'INT_X9Y9'")]
#[case::name(
    bits("INT_X0Y0.FF.TYPO", 0, 1),
    "tile type INT has no feature 'FF.TYPO' (from INT_X0Y0.FF.TYPO)"
)]
#[case::undocumented_pip(
    bits("INT_X0Y0.C.VCC", 0, 1),
    "tile type INT has no feature 'C.VCC' (from INT_X0Y0.C.VCC)"
)]
#[case::bit(
    bits("INT_X0Y0.LUT.INIT", 0, 3),
    "feature INT_X0Y0.LUT.INIT has no bit 2"
)]
#[case::address_above_the_width(
    bits("INT_X0Y0.LUT.INIT", 7, 1),
    "feature INT_X0Y0.LUT.INIT has no bit 7"
)]
#[case::other_fasm_tile_type(
    bits("HALF_X0Y1.LUT.INIT", 0, 1),
    "tile type INT has no feature 'LUT.INIT' (from HALF_X0Y1.LUT.INIT)"
)]
fn unknown_feature_is_rejected(
    device: Device,
    #[case] feature: FeatureBits<'_>,
    #[case] message: &str,
) {
    assert_eq!(device.resolve(feature).unwrap_err().to_string(), message);
}

#[rstest]
#[case(("INT_X0Y0", "LONG1"), ("HALF_X0Y1", "LONG0"), true)]
#[case(("INT_X0Y0", "LONG0"), ("HALF_X0Y1", "LONG0"), false)]
#[case(("INT_X0Y0", "A"), ("INT_X0Y0", "B"), false)]
fn wires_joined_across_tiles_share_a_node(
    #[values(
        device(FormatVersion::V6),
        device(FormatVersion::V8),
        device(FormatVersion::V9)
    )]
    device: Device,
    #[case] first: (&str, &str),
    #[case] second: (&str, &str),
    #[case] shared: bool,
) {
    assert_eq!(node(&device, first) == node(&device, second), shared);
}

#[rstest]
#[case::downhill_in_every_tile(
    Device::downhill,
    "OUT",
    &["X0Y0/IN -> I0", "X0Y0/IN -> I3", "X1Y0/OUT -> I1"]
)]
#[case::uphill(Device::uphill, "OUT", &["X1Y0/Q -> OUT", "X1Y0/O -> OUT"])]
#[case::downhill_into_a_site(Device::downhill, "I0", &[])]
#[case::uphill_into_a_site(Device::uphill, "O", &[])]
fn node_lists_its_nameable_pips_in_id_order(
    #[values(
        source_first_device(FormatVersion::V6),
        source_first_device(FormatVersion::V9)
    )]
    source_first_device: Device,
    #[case] pips: fn(&Device, NodeId) -> Vec<PipId>,
    #[case] wire: &str,
    #[case] expected: &[&str],
) {
    let pips = pips(
        &source_first_device,
        node(&source_first_device, ("X1Y0", wire)),
    );
    let names: Vec<_> = pips
        .iter()
        .map(|&pip| source_first_device.pip_name(pip).to_string())
        .collect();
    assert_eq!(names, expected);
    assert!(pips.is_sorted());
}

#[rstest]
#[case::inside_a_site("I0", "O")]
#[case::reversed("I0", "IN")]
fn missing_pip_is_rejected(
    #[values(
        source_first_device(FormatVersion::V6),
        source_first_device(FormatVersion::V9)
    )]
    source_first_device: Device,
    #[case] source: &str,
    #[case] destination: &str,
) {
    let wire = |name| wire(&source_first_device, ("X0Y0", name));
    assert_eq!(
        source_first_device
            .pip(wire(source), wire(destination))
            .unwrap_err()
            .to_string(),
        format!("the device has no PIP from X0Y0/{source} to X0Y0/{destination}")
    );
}

#[rstest]
#[case("GND", Some(Constant::Gnd))]
#[case("VCC", Some(Constant::Vcc))]
#[case("A", None)]
fn tie_off(device: Device, #[case] wire: &str, #[case] constant: Option<Constant>) {
    let wire = self::wire(&device, ("INT_X0Y0", wire));
    assert_eq!(device.tie_off(wire), constant);
}

#[rstest]
#[case::plain(device, ("INT_X0Y0", "A"), "B", Ok(vec!["INT_X0Y0.B.A"]))]
#[case::route_through(
    device,
    ("INT_X0Y0", "CLK_IN"),
    "CLK_OUT",
    Ok(vec!["INT_X0Y0.BUFHCE.BUFHCE_X1Y1.IN_USE", "INT_X0Y0.BUFHCE.BUFHCE_X1Y1.ZINV_CE"])
)]
#[case::unknown_route_through(
    device,
    ("INT_X0Y0", "LUT_IN"),
    "LUT_OUT",
    Err("no configuration is known for a route through SLICEL SLICE_X3Y0 from A1 to A")
)]
#[case::name_before_needs(
    source_first_device,
    ("X1Y0", "O"),
    "OUT",
    Ok(vec!["X1Y0.O.OUT", "X1Y0.A.FF.BYPASS", "X1Y0.OUT.DRIVE"])
)]
#[case::permanent_without_a_feature(source_first_device, ("X0Y0", "O"), "D", Ok(vec![]))]
fn pip_configuration(
    #[case] device: fn(FormatVersion) -> Device,
    #[case] source: (&str, &str),
    #[case] destination: &str,
    #[case] expected: Result<Vec<&str>, &str>,
    #[values(FormatVersion::V6, FormatVersion::V8, FormatVersion::V9)] version: FormatVersion,
) {
    let device = device(version);
    let pip = pip(&device, source, destination);
    let configuration = device.configuration(pip).map_err(|error| error.to_string());
    assert_eq!(
        configuration,
        expected
            .map(|names| names.into_iter().map(str::to_owned).collect())
            .map_err(str::to_owned)
    );
}

#[rstest]
#[case(device(FormatVersion::V6), "INT_X0Y0.SLICEL_X1.ALUT.INIT", Some(("SLICE_X3Y0", "ALUT.INIT")))]
#[case(device(FormatVersion::V6), "INT_X0Y0.BUFHCE.BUFHCE_X1Y1.IN_USE", Some(("BUFHCE_X1Y13", "IN_USE")))]
#[case(device(FormatVersion::V6), "INT_X0Y0.LUT.INIT", None)]
#[case(source_first_device(FormatVersion::V6), "X1Y0.A.INIT", Some(("X1Y0.A", "INIT")))]
#[case::longest_prefix(source_first_device(FormatVersion::V6), "X1Y0.A.FF.ENABLE", Some(("X1Y0.A.FF", "ENABLE")))]
fn site_feature_is_found_by_its_full_name(
    #[case] device: Device,
    #[case] name: &str,
    #[case] expected: Option<(&str, &str)>,
) {
    let found = device.find_site_feature(name);
    let found = found
        .as_ref()
        .map(|found| (device.site_name(found.site), found.name.as_str()));
    assert_eq!(found, expected);
    if let Some((site, short)) = expected {
        let site = device.site(site).unwrap();
        assert_eq!(device.site_feature(site, short).unwrap(), name);
    }
}

#[rstest]
fn unknown_site_names_are_rejected(device: Device) {
    assert!(matches!(
        device.site("SLICE_X9Y9"),
        Err(DeviceError::UnknownSite { .. })
    ));
    let site = device.site("SLICE_X2Y0").unwrap();
    assert_eq!(
        device.pin(site, "NC").unwrap_err().to_string(),
        "Bel SLICE_X2Y0 has no routable pin 'NC'"
    );
    let tie_off = device.site("TIEOFF_X0Y0").unwrap();
    assert_eq!(
        device.site_feature(tie_off, "X").unwrap_err().to_string(),
        "the feature prefix of TIEOFF Bels such as TIEOFF_X0Y0 is not known. Write the features \
         on lines of their own, with their full names"
    );
}

fn written_setting(device: &Device, site: SiteId, setting: &Setting) -> String {
    match &setting.value {
        SettingKind::Word(feature) => {
            format!("{} = {}", setting.name, device.feature_name(site, *feature))
        }
        SettingKind::Options(options) => {
            let options = options.iter().map(|(option, features)| {
                let features = features.iter();
                let names = features.map(|&feature| device.feature_name(site, feature));
                format!("{option}: {}", names.collect::<Vec<_>>().join(" + "))
            });
            format!(
                "{} = {}",
                setting.name,
                options.collect::<Vec<_>>().join(", ")
            )
        }
    }
}

#[rstest]
#[case::word(device, "SLICE_X3Y0", &["ALUT.INIT = INT_X0Y0.SLICEL_X1.ALUT.INIT"])]
#[case::options(
    device,
    "SLICE_X2Y0",
    &[
        "AFF.ZINI = ON: INT_X0Y0.SLICEL_X0.AFF.ZINI, OFF: ",
        "AFFMUX = NONE: , O6: INT_X0Y0.SLICEL_X0.AFFMUX.O6, O5: INT_X0Y0.SLICEL_X0.AFFMUX.O5",
    ]
)]
#[case::option_with_two_features(
    device,
    "BUFHCE_X1Y13",
    &[
        "CE = USED: INT_X0Y0.BUFHCE.BUFHCE_X1Y1.IN_USE, ALWAYS: \
         INT_X0Y0.BUFHCE.BUFHCE_X1Y1.IN_USE + INT_X0Y0.BUFHCE.BUFHCE_X1Y1.ZINV_CE",
    ]
)]
#[case::none(device, "TIEOFF_X0Y0", &[])]
#[case::second_tile_of_a_type(source_first_device, "X1Y0.A", &["INIT = X1Y0.A.INIT"])]
#[case::site_inside_the_prefix_of_another(
    source_first_device,
    "X0Y0.A.FF",
    &["ENABLE = ON: X0Y0.A.FF.ENABLE, OFF: ", "BYPASS = ON: X0Y0.A.FF.BYPASS, OFF: "]
)]
fn site_lists_its_settings(
    #[case] device: fn(FormatVersion) -> Device,
    #[case] site: &str,
    #[case] expected: &[&str],
) {
    let device = device(FormatVersion::V6);
    let site = device.site(site).unwrap();
    let settings = device.settings(site);
    let texts: Vec<_> = settings
        .iter()
        .map(|setting| written_setting(&device, site, setting))
        .collect();
    assert_eq!(texts, expected);
    for setting in settings {
        assert_eq!(device.setting(site, &setting.name), Ok(setting));
    }
}

fn written_lut(device: &Device, site: SiteId, lut: &Lut) -> String {
    let outputs = lut.outputs.iter();
    let outputs = outputs.map(|output| format!("; {} = {}", output.name, output.inputs.join(" ")));
    let init = device.feature_name(site, lut.init);
    format!("{} {init}{}", lut.name, outputs.collect::<String>())
}

#[rstest]
#[case::two_outputs(
    device,
    "SLICE_X3Y0",
    &["ALUT INT_X0Y0.SLICEL_X1.ALUT.INIT; O6 = A1 A2; O5 = A1; HIGH = A1"]
)]
#[case::one_output(source_first_device, "X1Y0.A", &["LUT X1Y0.A.INIT; O = I0 I1 I2 I3"])]
#[case::none(source_first_device, "X1Y0.A.FF", &[])]
fn site_lists_its_luts(
    #[case] device: fn(FormatVersion) -> Device,
    #[case] site: &str,
    #[case] expected: &[&str],
) {
    let device = device(FormatVersion::V6);
    let site = device.site(site).unwrap();
    let luts = device.luts(site);
    let texts: Vec<_> = luts
        .iter()
        .map(|lut| written_lut(&device, site, lut))
        .collect();
    assert_eq!(texts, expected);
    for lut in luts {
        assert_eq!(device.lut(site, &lut.name), Ok(lut));
    }
}

#[rstest]
#[case(
    device(FormatVersion::V6),
    "SLICE_X2Y0",
    "ALUT",
    "ALUT.INIT",
    "AFF.ZINI, AFFMUX"
)]
#[case(
    source_first_device(FormatVersion::V6),
    "X0Y0.A.FF",
    "LUT",
    "INIT",
    "ENABLE, BYPASS"
)]
fn unknown_lut_or_setting_is_rejected(
    #[case] device: Device,
    #[case] name: &str,
    #[case] lut: &str,
    #[case] setting: &str,
    #[case] known: &str,
) {
    let site = device.site(name).unwrap();
    assert_eq!(
        device.lut(site, lut).unwrap_err().to_string(),
        format!("Bel {name} has no LUT '{lut}'. It has no LUTs")
    );
    assert_eq!(
        device.setting(site, setting).unwrap_err().to_string(),
        format!("Bel {name} has no setting '{setting}'. Its settings are {known}")
    );
}

#[rstest]
#[case(device(FormatVersion::V6), &["part-1"])]
#[case(source_first_device(FormatVersion::V6), &["part-a", "part-b"])]
fn device_lists_its_parts(#[case] device: Device, #[case] parts: &[&str]) {
    assert_eq!(device.parts(), parts);
}

#[test]
fn missing_file_is_an_io_error() {
    let Err(error) = Device::open(Path::new("/nonexistent/chipdb.bin")) else {
        panic!("a missing file loaded");
    };
    assert!(error.to_string().starts_with("/nonexistent/chipdb.bin: "));
    assert!(matches!(
        error,
        LoadError::ChipDb {
            source: ChipDbError::Io(_),
            ..
        }
    ));
}

#[rstest]
#[case::every_name_in_the_chip_data(&[])]
#[case::names_compiled_into_nextpnr(&["LOGIC"])]
fn file_without_fasm_names_is_rejected(#[case] known_ids: &[&str]) {
    let chip_data = Fabric {
        known_ids: known_ids.iter().map(|&name| name.to_owned()).collect(),
        tile_types: vec![FabricTileType {
            name: "LOGIC".to_owned(),
            ..FabricTileType::default()
        }],
        grid: vec![vec![0]],
        nodes: vec![],
    }
    .to_bytes(FormatVersion::V6);
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), &chip_data).unwrap();
    for (loaded, name) in [
        (Device::open(file.path()), file.path().display().to_string()),
        (
            Device::from_bytes(&chip_data),
            "the chip database".to_owned(),
        ),
    ] {
        let Err(error) = loaded else {
            panic!("a chip database without FASM names loaded");
        };
        assert_eq!(
            error.to_string(),
            format!("{name} has no FASM section. Regenerate it with FASM names.")
        );
    }
}

/// One tile with a site on `source` and `destination`. FASM names the PIP between them, and
/// not the PIP from `inside`.
struct Names {
    tile: &'static str,
    site: &'static str,
    site_type: &'static str,
    pin: &'static str,
    source: &'static str,
    destination: &'static str,
    inside: &'static str,
    lut: &'static str,
    lut_output: &'static str,
    setting: &'static str,
    option: &'static str,
}

const NAMES: Names = Names {
    tile: "X1Y2",
    site: "X1Y2.A.FF",
    site_type: "FF",
    pin: "D",
    source: "IN",
    destination: "OUT",
    inside: "$UserCLK",
    lut: "ALUT",
    lut_output: "O6",
    setting: "AFF.INIT",
    option: "1.0 \"V\"",
};

impl Names {
    fn load(&self) -> Result<Device, LoadError> {
        let pip = |source| FabricPip {
            source,
            destination: 1,
        };
        let chip_data = Fabric {
            tile_types: vec![FabricTileType {
                name: "LOGIC".to_owned(),
                wires: [self.source, self.destination, self.inside]
                    .map(str::to_owned)
                    .to_vec(),
                pips: vec![pip(0), pip(2)],
                ..FabricTileType::default()
            }],
            grid: vec![vec![0]],
            ..Fabric::default()
        }
        .to_bytes(FormatVersion::V6);
        let section = FasmSection {
            known_ids: vec![],
            parts: vec!["part-1".to_owned()],
            tiles: vec![fasm_section::Tile {
                name: self.tile.to_owned(),
                tile_type: 0,
                sites: vec![self.site.to_owned()],
            }],
            tile_types: vec![fasm_section::TileType {
                chip_type: 0,
                pips: vec![
                    Some(fasm_section::Pip {
                        kind: PipKind::Always,
                        elsewhere: false,
                        through: None,
                        feature: None,
                        needs: vec![],
                    }),
                    None,
                ],
                sites: vec![fasm_section::Site {
                    site_type: self.site_type.to_owned(),
                    prefix: None,
                    pins: vec![fasm_section::Pin {
                        name: self.pin.to_owned(),
                        wire: 0,
                        direction: fasm_section::PinDirection::Input,
                        constant: None,
                    }],
                    luts: vec![Lut {
                        name: self.lut.to_owned(),
                        init: 0,
                        outputs: vec![LutOutput {
                            name: self.lut_output.to_owned(),
                            inputs: vec![],
                            first_bit: 0,
                        }],
                    }],
                    settings: vec![Setting {
                        name: self.setting.to_owned(),
                        value: SettingKind::Options(vec![(self.option.to_owned(), vec![])]),
                    }],
                }],
                features: vec![fasm_section::Feature {
                    name: "INIT".to_owned(),
                    width: 1,
                    bits: vec![],
                }],
            }],
        };
        Device::from_bytes(
            &with_fasm_section(&chip_data, &section).expect("the section fits the chip"),
        )
    }
}

#[rstest]
#[case::pin(Names { pin: "I[0]", ..NAMES })]
#[case::wires(Names { source: "c0.in[0]", destination: "c0.out[1]", ..NAMES })]
fn part_of_a_bus_can_have_an_index(#[case] names: Names) {
    assert!(names.load().is_ok());
}

#[test]
fn wire_that_no_nameable_pip_touches_can_have_any_name() {
    let device = NAMES.load().unwrap();
    let tile = device.tile(NAMES.tile).unwrap();
    assert!(device.wire(tile, NAMES.inside).is_ok());
}

#[rstest]
#[case::tile(Names { tile: "X1.Y2", ..NAMES }, NameKind::Tile, "X1.Y2")]
#[case::site(Names { site: "X1Y2.0", ..NAMES }, NameKind::Site, "X1Y2.0")]
#[case::site_type(Names { site_type: "LUT-4", ..NAMES }, NameKind::SiteType, "LUT-4")]
#[case::pin(Names { pin: "I.0", ..NAMES }, NameKind::Pin, "I.0")]
#[case::source(Names { source: "0IN", ..NAMES }, NameKind::Wire, "0IN")]
#[case::destination(Names { destination: "A-OUT", ..NAMES }, NameKind::Wire, "A-OUT")]
#[case::lut(Names { lut: "A.LUT", ..NAMES }, NameKind::Lut, "A.LUT")]
#[case::lut_output(Names { lut_output: "6", ..NAMES }, NameKind::LutOutput, "6")]
#[case::setting(Names { setting: "AFF.0", ..NAMES }, NameKind::Setting, "AFF.0")]
#[case::option(Names { option: "A\nB", ..NAMES }, NameKind::Option, "A\\nB")]
fn name_that_is_not_valid_is_rejected(
    #[case] names: Names,
    #[case] expected: NameKind,
    #[case] text: &str,
) {
    let Err(error) = names.load() else {
        panic!("a device with the {expected} name {text} loaded");
    };
    assert_eq!(
        error.to_string(),
        format!(
            "the chip database: the {expected} name '{text}' is not valid. A name starts \
             with a letter and has only letters, digits and '_'. The name of a pin or a wire can \
             have indices, such as [0]. The name of a site, a setting or a wire can join such \
             names with dots. The name of an option can be any text on one line. Correct the chip \
             database generator."
        )
    );
}
