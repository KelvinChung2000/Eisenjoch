use himbaechel_chipdb::chipdb::fabric::{
    Fabric, FabricBel, FabricBelPin, FabricPip, FabricTileType, FabricWire,
};
use himbaechel_chipdb::chipdb::*;
use himbaechel_chipdb::netlist::PortType;
use rstest::rstest;

fn fabric(known_ids: &[&str]) -> Fabric {
    let texts = |names: &[&str]| names.iter().map(|&name| name.to_owned()).collect();
    Fabric {
        known_ids: texts(known_ids),
        tile_types: vec![
            FabricTileType {
                name: "SWITCH".to_owned(),
                wires: texts(&["IN", "MID", "OUT"]),
                pips: vec![
                    FabricPip {
                        source: 0,
                        destination: 1,
                    },
                    FabricPip {
                        source: 1,
                        destination: 2,
                    },
                    FabricPip {
                        source: 0,
                        destination: 2,
                    },
                ],
                bels: vec![],
            },
            FabricTileType {
                name: "LOGIC".to_owned(),
                wires: texts(&["A", "F"]),
                pips: vec![],
                bels: vec![FabricBel {
                    name: "LUT".to_owned(),
                    bel_type: "LUT1".to_owned(),
                    pins: vec![
                        FabricBelPin {
                            name: "I".to_owned(),
                            wire: 0,
                            direction: PortType::In,
                        },
                        FabricBelPin {
                            name: "O".to_owned(),
                            wire: 1,
                            direction: PortType::Out,
                        },
                    ],
                    ..FabricBel::default()
                }],
            },
        ],
        grid: vec![vec![0, 1, 0], vec![1, 0, 1]],
        nodes: vec![
            vec![
                FabricWire { tile: 4, wire: 2 },
                FabricWire { tile: 0, wire: 0 },
                FabricWire { tile: 5, wire: 0 },
            ],
            vec![
                FabricWire { tile: 1, wire: 1 },
                FabricWire { tile: 2, wire: 0 },
            ],
        ],
    }
}

fn load(known_ids: &[&str], version: FormatVersion) -> ChipDb {
    let fabric = fabric(known_ids);
    ChipDb::from_bytes_with_known_constids(&fabric.to_bytes(version), &fabric.known_ids)
        .expect("a fabric gives a valid chip database")
}

#[rstest]
#[case::every_id_in_the_file(&[])]
#[case::ids_known_to_the_reader(&["LUT1", "UNUSED", "MID"])]
fn a_fabric_keeps_its_names(
    #[case] known_ids: &[&str],
    #[values(FormatVersion::V6, FormatVersion::V8, FormatVersion::V9)] version: FormatVersion,
) {
    let db = load(known_ids, version);
    assert_eq!(db.chip_db_version(), version as i32);
    assert_eq!((db.width(), db.height()), (3, 2));
    let types: Vec<_> = (0..db.num_tiles())
        .map(|tile| db.tile_type_name(tile))
        .collect();
    assert_eq!(
        types,
        ["SWITCH", "LOGIC", "SWITCH", "LOGIC", "SWITCH", "LOGIC"]
    );
    let wires: Vec<_> = (0..3)
        .map(|wire| db.wire_name(WireId::new(0, wire)))
        .collect();
    assert_eq!(wires, ["IN", "MID", "OUT"]);
    let bel = BelId::new(3, 0);
    assert_eq!((db.bel_name(bel), db.bel_type(bel)), ("LUT", "LUT1"));
}

#[test]
fn a_fabric_joins_wires_by_pips() {
    let db = load(&[], FormatVersion::V6);
    let pip = PipId::new(2, 1);
    assert_eq!(db.pip_src_tile_wire(pip), WireId::new(2, 1));
    assert_eq!(db.pip_dst_tile_wire(pip), WireId::new(2, 2));

    let wire = WireId::new(2, 2);
    let mut uphill = Vec::new();
    db.pips_uphill_cb(wire, |pip| uphill.push(pip));
    assert_eq!(uphill, [PipId::new(2, 1), PipId::new(2, 2)]);
    let mut downhill = Vec::new();
    db.pips_downhill_cb(WireId::new(2, 1), |pip| downhill.push(pip));
    assert_eq!(downhill, [PipId::new(2, 1)]);
}

#[test]
fn a_fabric_joins_bel_pins_to_wires() {
    let db = load(&[], FormatVersion::V6);
    let pins: Vec<_> = db
        .bel_info(BelId::new(1, 0))
        .pins
        .get()
        .iter()
        .map(|pin| (db.constid_str(pin.name), pin.wire, pin.dir))
        .collect();
    assert_eq!(pins, [(Some("I"), 0, 0), (Some("O"), 1, 1)]);

    let refs: Vec<_> = db
        .wire_info(WireId::new(1, 1))
        .bel_pins
        .get()
        .iter()
        .map(|pin| (pin.bel, db.constid_str(pin.pin)))
        .collect();
    assert_eq!(refs, [(0, Some("O"))]);
}

#[rstest]
#[case::root(WireId::new(4, 2))]
#[case::member_up_and_left(WireId::new(0, 0))]
#[case::member_to_the_right(WireId::new(5, 0))]
fn a_node_reaches_across_tiles(
    #[case] wire: WireId,
    #[values(FormatVersion::V6, FormatVersion::V8, FormatVersion::V9)] version: FormatVersion,
) {
    let db = load(&[], version);
    assert_eq!(db.canonical_wire(wire), WireId::new(4, 2));
    let mut members = Vec::new();
    db.node_members_cb(wire, |member| members.push(member));
    members.sort();
    assert_eq!(
        members,
        [WireId::new(0, 0), WireId::new(4, 2), WireId::new(5, 0)]
    );
}

/// Two tiles of 40 wires in a row. Wire 20 of the first is the root of the node of wire 3 of
/// the second.
fn wide(version: FormatVersion) -> ChipDb {
    let fabric = Fabric {
        tile_types: vec![FabricTileType {
            name: "WIDE".to_owned(),
            wires: (0..40).map(|wire| format!("W{wire}")).collect(),
            ..FabricTileType::default()
        }],
        grid: vec![vec![0, 0]],
        nodes: vec![vec![
            FabricWire { tile: 0, wire: 20 },
            FabricWire { tile: 1, wire: 3 },
        ]],
        ..Fabric::default()
    };
    ChipDb::from_bytes(&fabric.to_bytes(version)).expect("a fabric gives a valid chip database")
}

#[rstest]
#[case::root(WireId::new(0, 20), Some(WireId::new(0, 20)))]
#[case::member(WireId::new(1, 3), Some(WireId::new(0, 20)))]
#[case::before_the_root(WireId::new(0, 19), None)]
#[case::after_the_root(WireId::new(0, 21), None)]
#[case::first_wire_past_the_chunks(WireId::new(0, 32), None)]
#[case::last_wire(WireId::new(0, 39), None)]
#[case::last_wire_of_the_member_tile(WireId::new(1, 39), None)]
fn every_version_gives_a_wire_the_same_node(
    #[case] wire: WireId,
    #[case] root: Option<WireId>,
    #[values(FormatVersion::V6, FormatVersion::V8, FormatVersion::V9)] version: FormatVersion,
) {
    let db = wide(version);
    assert_eq!(db.canonical_wire(wire), root.unwrap_or(wire));
    assert_eq!(db.node_id(wire), root.and_then(|root| db.node_id(root)));
    assert_eq!(db.node_id(wire).is_some(), root.is_some());
    let mut others = 0;
    db.node_wires_cb(wire, |_| others += 1);
    assert_eq!(others, usize::from(root.is_some()));
    assert_eq!(db.wire_timing_index(wire), -1);
}

#[test]
fn a_wire_past_the_chunks_has_no_node_reference() {
    let db = wide(FormatVersion::V9);
    assert!(db.node_ref(WireId::new(0, 31)).is_some());
    assert!(db.node_ref(WireId::new(0, 32)).is_none());
}
