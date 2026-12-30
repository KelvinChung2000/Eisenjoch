mod common;

use common::fabric::{database, load, Bels};
use common::{technology_in, FABULOUS, XC7};
use eisenjoch_db::chipdb::fabric::{
    Fabric, FabricBel, FabricBelPin, FabricPip, FabricTileType, FabricWire,
};
use eisenjoch_db::netlist::PortType;
use eisenjoch_synth::{Device, Sites, TechnologyError};
use rstest::rstest;

const LUTS: Bels = Bels::new("SLICE_LUTX", 5);
const MEMORY_LUTS: Bels = Bels::new("SLICE_LUTX", 3).with_pin("WE");
const CARRIES: Bels = Bels::new("CARRY4", 7).linked("CO3", "CIN", 3);
const DSPS: Bels = Bels::new("DSP48E1_DSP48E1", 5).linked("PCOUT0", "PCIN0", 5);

#[rstest]
#[case::xc7(XC7, &[LUTS, MEMORY_LUTS, CARRIES, DSPS], (4, 1, 5), &[("$adder", Some(3)), ("$mul_add", Some(5))])]
#[case::odd_half_of_a_site(
    XC7,
    &[Bels::new("SLICE_LUTX", 9).with_pin("WE"), CARRIES, DSPS, Bels::new("RAMB18E1_RAMB18E1", 2)],
    (4, 4, 7),
    &[("$flip_flop", None)]
)]
#[case::no_dsp(XC7, &[LUTS, MEMORY_LUTS, CARRIES], (4, 1, 0), &[("$adder", Some(3)), ("$mul_add", None)])]
#[case::fabulous(
    FABULOUS,
    &[Bels::new("FABULOUS_LC", 20).linked("Co", "Ci", 8), Bels::new("MULADD", 2)],
    (20, 0, 2),
    &[("$adder", Some(8)), ("$mul_add", None)]
)]
#[ignore = "requires EISENJOCH_SV_ELAB"]
fn a_device_comes_from_its_chip_database(
    #[case] technology: &str,
    #[case] bels: &[Bels],
    #[case] (sites, memory_sites, blocks): (u64, u64, u64),
    #[case] chains: &[(&str, Option<usize>)],
) {
    let device = technology_in(technology).device(&database(bels)).unwrap();
    let capacity = device.capacity();
    assert_eq!(
        (capacity.sites(), capacity.blocks().total()),
        (Sites(sites), blocks)
    );
    assert_eq!(device.memory_sites(), Sites(memory_sites));
    for (cell, length) in chains {
        assert_eq!(device.chain_length(cell), *length, "{cell}");
    }
}

#[rstest]
#[case::no_lut(&[CARRIES, DSPS], "The device has no `SLICE_LUTX` BEL")]
#[case::no_memory_pin(&[LUTS, CARRIES, DSPS], "`SLICE_LUTX` BELs have the pin `WE`")]
#[case::no_pin(
    &[MEMORY_LUTS, DSPS, Bels::new("CARRY4", 7).linked("CO3", "CI", 3)],
    "No `CARRY4` BEL of the device has the pin `CIN`"
)]
#[case::no_link(
    &[MEMORY_LUTS, DSPS, Bels::new("CARRY4", 7).linked("CO3", "CIN", 1)],
    "from pin `CO3` of one `CARRY4` BEL to pin `CIN` of another"
)]
#[ignore = "requires EISENJOCH_SV_ELAB"]
fn a_database_of_another_technology_is_an_error(#[case] bels: &[Bels], #[case] expected: &str) {
    let device = technology_in(XC7).device(&database(bels));
    let error = device.unwrap_err().to_string();
    assert!(error.contains(expected), "{error}");
}

/// A column of FABulous logic cells, each in a tile of its own. The carry goes through
/// `pips` PIPs, and into the next tile where `links` says so.
fn column(links: &[bool], pips: usize) -> Fabric {
    let pin = |name: &str, wire, direction| FabricBelPin {
        name: name.to_owned(),
        wire,
        direction,
    };
    let below = 1;
    let cell = FabricBel {
        name: "LC".to_owned(),
        bel_type: "FABULOUS_LC".to_owned(),
        pins: vec![
            pin("Co", 0, PortType::Out),
            pin("Ci", pips + below, PortType::In),
        ],
        ..FabricBel::default()
    };
    let tile_type = FabricTileType {
        name: "LOGIC".to_owned(),
        wires: (0..=pips + below).map(|wire| format!("W{wire}")).collect(),
        pips: (0..pips)
            .map(|at| FabricPip {
                source: at + below,
                destination: at + below + 1,
            })
            .collect(),
        bels: vec![cell],
    };
    let tiles = links.len();
    let nodes = (0..tiles).filter(|tile| links[*tile]).map(|tile| {
        let next = (tile + 1) % tiles;
        vec![
            FabricWire { tile, wire: 0 },
            FabricWire {
                tile: next,
                wire: below,
            },
        ]
    });
    Fabric {
        tile_types: vec![tile_type],
        grid: vec![vec![0]; tiles],
        nodes: nodes.collect(),
        ..Fabric::default()
    }
}

#[rstest]
#[case::whole(&[true, true, true, true, false], 1, Some(5))]
#[case::broken(&[true, false, true, true, false], 1, Some(3))]
#[case::ring(&[true, true, true, true, true], 1, Some(5))]
#[case::no_pip(&[true, true, false], 0, Some(3))]
#[case::long_way(&[true, true, false], 8, Some(3))]
#[case::too_long_a_way(&[true, true, false], 9, None)]
#[case::no_link(&[false, false, false], 1, None)]
#[ignore = "requires EISENJOCH_SV_ELAB"]
fn the_wires_between_tiles_give_the_longest_chain(
    #[case] links: &[bool],
    #[case] pips: usize,
    #[case] length: Option<usize>,
) {
    let device: Result<Device, TechnologyError> =
        technology_in(FABULOUS).device(&load(&column(links, pips)));
    if length.is_some() {
        assert_eq!(device.unwrap().chain_length("$adder"), length);
    } else {
        let error = device.unwrap_err().to_string();
        assert!(error.contains("No dedicated wires"), "{error}");
    }
}
