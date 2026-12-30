use himbaechel_chipdb::chipdb::fabric::{
    Fabric, FabricBel, FabricBelPin, FabricSite, FabricTileType, XilinxFabric,
};
use himbaechel_chipdb::chipdb::*;
use himbaechel_chipdb::netlist::PortType::{self, In, InOut, Out};
use rstest::rstest;

const PKGPIN: u32 = BelDataPod::FLAG_PKGPIN;

fn bel(flags: u32, directions: &[PortType], site: SiteKey) -> FabricBel {
    let pins = directions.iter().map(|&direction| FabricBelPin {
        name: "P".to_owned(),
        wire: 0,
        direction,
    });
    FabricBel {
        name: "B".to_owned(),
        bel_type: "B".to_owned(),
        pins: pins.collect(),
        flags,
        site,
    }
}

fn fabric(bels: Vec<FabricBel>) -> Fabric {
    Fabric {
        tile_types: vec![FabricTileType {
            name: "IOB".to_owned(),
            wires: vec!["P".to_owned()],
            bels,
            ..FabricTileType::default()
        }],
        grid: vec![vec![0, 0]],
        ..Fabric::default()
    }
}

fn bels_of_pads(db: &ChipDb) -> Vec<Vec<usize>> {
    db.pads(0).iter().map(|pad| pad.bels().to_vec()).collect()
}

#[rstest]
#[case::bare_pad(PKGPIN, &[InOut], true)]
#[case::io_buffer_with_its_pad(PKGPIN, &[In, In, Out], false)]
#[case::io_buffer_with_a_pad_pin(PKGPIN, &[InOut, In], false)]
#[case::pull_resistor(0, &[InOut], false)]
fn a_pad_is_a_package_pin_with_only_inout_pins(
    #[case] flags: u32,
    #[case] directions: &[PortType],
    #[case] expected: bool,
) {
    let fabric = fabric(vec![bel(flags, directions, SiteKey::default())]);
    let db = ChipDb::from_bytes(&fabric.to_bytes(FormatVersion::V7)).unwrap();
    assert_eq!(db.bel_info(BelId::new(0, 0)).is_pad(), expected);
}

#[test]
fn the_variants_of_a_site_share_a_pad() {
    let keys = [(0, 0), (1, 0), (0, 1)].map(|(site, variant)| SiteKey { site, variant });
    let fabric = fabric(keys.map(|key| bel(PKGPIN, &[InOut], key)).to_vec());
    let db = |bytes: Vec<u8>| ChipDb::from_bytes(&bytes).unwrap();
    assert_eq!(
        bels_of_pads(&db(fabric.to_bytes(FormatVersion::V7))),
        [[0], [1], [2]]
    );
    let xilinx = XilinxFabric {
        fabric,
        sites: Vec::new(),
    };
    let db = db(xilinx.to_bytes(FormatVersion::V7));
    assert_eq!(bels_of_pads(&db), [vec![0, 2], vec![1]]);
}

#[rstest]
#[case(-1, None)]
#[case(0x0123_4502, Some(SiteKey { site: 0x2345, variant: 2 }))]
fn a_site_key_has_a_site_and_a_variant(#[case] packed: i32, #[case] key: Option<SiteKey>) {
    assert_eq!(SiteKey::unpack(packed), key);
}

#[test]
fn a_site_has_a_name_in_the_device_and_one_in_its_tile() {
    let xilinx = XilinxFabric {
        fabric: fabric(Vec::new()),
        sites: vec![FabricSite {
            tile: 1,
            prefix: "IOB".to_owned(),
            xy: [38, 58],
            xy_in_tile: [0, 1],
        }],
    };
    let db = ChipDb::from_bytes(&xilinx.to_bytes(FormatVersion::V7)).unwrap();
    let site = XilinxSite {
        name: "IOB_X38Y58".to_owned(),
        tile: 1,
        name_in_tile: "IOB_X0Y1".to_owned(),
    };
    assert_eq!(db.xilinx_sites().unwrap(), [site]);
}
