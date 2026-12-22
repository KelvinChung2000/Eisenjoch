use fasm_device::{
    Constant, Device, DeviceError, LoadError, NameKind, NodeId, PipId, PipKind, SetFeature, Target,
};
use himbaechel_chipdb::chipdb::fabric::{Fabric, FabricPip, FabricTileType};
use himbaechel_chipdb::chipdb::{ChipDbError, FormatVersion};
use himbaechel_chipdb::fasm_section::{self, FasmSection, with_fasm_section};
use rstest::{fixture, rstest};
use std::path::Path;

mod common;
use common::{source_first, two_tile};

#[fixture]
fn device(#[default(FormatVersion::V6)] version: FormatVersion) -> Device {
    Device::from_bytes(&two_tile::file(version)).unwrap()
}

#[fixture]
fn source_first_device(#[default(FormatVersion::V6)] version: FormatVersion) -> Device {
    Device::from_bytes(&source_first::file(version)).unwrap()
}

fn pip(device: &Device, (tile, source): (&str, &str), destination: &str) -> PipId {
    let tile = device.tile(tile).unwrap();
    let wire = |name| device.wire(tile, name).unwrap();
    device.pip(wire(source), wire(destination)).unwrap()
}

fn node(device: &Device, (tile, wire): (&str, &str)) -> NodeId {
    device.node(device.wire(device.tile(tile).unwrap(), wire).unwrap())
}

fn feature(text: &str) -> SetFeature {
    fasm::parse(text).unwrap().remove(0).set_feature.unwrap()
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
    #[values(FormatVersion::V6, FormatVersion::V9)] version: FormatVersion,
) {
    let device = device(version);
    let pip = pip(&device, source, destination);
    assert_eq!(device.kind(pip), kind);
    let configuration = device.configuration(pip).unwrap();
    assert_eq!(device.resolve(&configuration[0]).unwrap(), Target::Pip(pip));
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
        format!("the database has no feature for PIP {tile} VCC -> C")
    );
}

#[rstest]
#[case::site_setting(device(FormatVersion::V6), "INT_X0Y0.BUFHCE.BUFHCE_X1Y1.IN_USE")]
#[case::other_tile_type(device(FormatVersion::V6), "HALF_X0Y1.FF.ZINI")]
#[case::needed_by_a_named_pip(source_first_device(FormatVersion::V6), "X0Y0.OUT.DRIVE")]
#[case::highest_bit(source_first_device(FormatVersion::V6), "X0Y0.A.INIT[15:0] = 16'h8000")]
fn feature_that_names_no_pip_resolves_to_its_tile(#[case] device: Device, #[case] text: &str) {
    let feature = feature(text);
    let (tile, name) = feature.feature().split_once('.').unwrap();
    assert_eq!(
        device.resolve(&feature).unwrap(),
        Target::TileFeature {
            tile: device.tile(tile).unwrap(),
            name: name.to_owned(),
        }
    );
}

#[rstest]
#[case::tile("INT_X9Y9.FF.ZINI", "the device has no tile 'INT_X9Y9'")]
#[case::name(
    "INT_X0Y0.FF.TYPO",
    "tile type INT has no feature 'FF.TYPO' (from INT_X0Y0.FF.TYPO)"
)]
#[case::undocumented_pip(
    "INT_X0Y0.C.VCC",
    "tile type INT has no feature 'C.VCC' (from INT_X0Y0.C.VCC)"
)]
#[case::bit(
    "INT_X0Y0.LUT.INIT[2:0] = 3'b1",
    "feature INT_X0Y0.LUT.INIT has no bit 2"
)]
#[case::address_above_the_width("INT_X0Y0.LUT.INIT[7]", "feature INT_X0Y0.LUT.INIT has no bit 7")]
#[case::other_fasm_tile_type(
    "HALF_X0Y1.LUT.INIT[0]",
    "tile type INT has no feature 'LUT.INIT' (from HALF_X0Y1.LUT.INIT)"
)]
fn unknown_feature_is_rejected(device: Device, #[case] text: &str, #[case] message: &str) {
    assert_eq!(
        device.resolve(&feature(text)).unwrap_err().to_string(),
        message
    );
}

#[rstest]
#[case(("INT_X0Y0", "LONG1"), ("HALF_X0Y1", "LONG0"), true)]
#[case(("INT_X0Y0", "LONG0"), ("HALF_X0Y1", "LONG0"), false)]
#[case(("INT_X0Y0", "A"), ("INT_X0Y0", "B"), false)]
fn wires_joined_across_tiles_share_a_node(
    #[values(device(FormatVersion::V6), device(FormatVersion::V9))] device: Device,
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
    &["X0Y0 IN -> I0", "X0Y0 IN -> I3", "X1Y0 OUT -> I1"]
)]
#[case::uphill(Device::uphill, "OUT", &["X1Y0 Q -> OUT", "X1Y0 O -> OUT"])]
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
    let tile = source_first_device.tile("X0Y0").unwrap();
    let wire = |name| source_first_device.wire(tile, name).unwrap();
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
    let tile = device.tile("INT_X0Y0").unwrap();
    assert_eq!(device.tie_off(device.wire(tile, wire).unwrap()), constant);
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
    #[values(FormatVersion::V6, FormatVersion::V9)] version: FormatVersion,
) {
    let device = device(version);
    let pip = pip(&device, source, destination);
    let configuration = device.configuration(pip).map_err(|error| error.to_string());
    let names = configuration.map(|features| {
        features
            .iter()
            .map(|feature| feature.feature().to_owned())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        names,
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
        "site SLICE_X2Y0 has no routable pin 'NC'"
    );
    let tie_off = device.site("TIEOFF_X0Y0").unwrap();
    assert_eq!(
        device.site_feature(tie_off, "X").unwrap_err().to_string(),
        "the feature prefix of TIEOFF sites such as TIEOFF_X0Y0 is not known. Write the \
         features with their full names outside the instance"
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
}

const NAMES: Names = Names {
    tile: "X1Y2",
    site: "X1Y2.A.FF",
    site_type: "FF",
    pin: "D",
    source: "IN",
    destination: "OUT",
    inside: "$UserCLK",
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
                        kind: fasm_section::PipKind::Always,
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
                }],
                features: vec![],
            }],
        };
        Device::from_bytes(&with_fasm_section(&chip_data, &section).unwrap())
    }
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
#[case::pin(Names { pin: "I[0]", ..NAMES }, NameKind::Pin, "I[0]")]
#[case::source(Names { source: "0IN", ..NAMES }, NameKind::Wire, "0IN")]
#[case::destination(Names { destination: "A.OUT", ..NAMES }, NameKind::Wire, "A.OUT")]
fn name_that_fasmpp_cannot_write_is_rejected(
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
            "the chip database: FASM++ cannot write the {expected} name '{text}'. A name starts \
             with a letter and has only letters, digits and '_'. A site name can join such names \
             with dots. Correct the chip database generator."
        )
    );
}
