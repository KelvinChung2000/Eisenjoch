//! What the engine reads from the device section, on an invented tile type.

mod common;

use std::sync::Arc;

use eisenjoch::chipdb::device_section::{
    with_device_section, DeviceSection, LutType, Site, TileType,
};
use eisenjoch::chipdb::fabric::{Fabric, FabricBel, FabricBelPin, FabricPip, FabricTileType};
use eisenjoch::chipdb::{BelId, ChipDb, FormatVersion, PipId};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::{Context, SiteRouter};
use eisenjoch::netlist::PortType;
use rstest::rstest;

const WIRES: [&str; 11] = [
    "A0", "A1", "B0", "B1", "OUT", "LA0", "LA1", "LB0", "LB1", "OA", "OB",
];
const SLOT_A: i32 = 0;
const SLOT_B: i32 = 1;
const THROUGH_SLOT_B: i32 = 4;
const BLOCKED: i32 = 5;

fn wire(name: &str) -> usize {
    let found = WIRES.iter().position(|wire| *wire == name);
    found.expect("the tile type has the wire")
}

fn wires(names: &[&str]) -> Vec<u32> {
    names.iter().map(|name| wire(name) as u32).collect()
}

fn texts(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

fn lut_bel(name: &str, pins: &[(&str, &str, PortType)]) -> FabricBel {
    let pins = pins.iter().map(|&(name, at, direction)| FabricBelPin {
        name: name.to_owned(),
        wire: wire(at),
        direction,
    });
    FabricBel {
        name: name.to_owned(),
        bel_type: "LUT".to_owned(),
        pins: pins.collect(),
        ..FabricBel::default()
    }
}

/// Two LUT slots in one site. The inputs of slot B are also the write address of the LUT in slot A.
fn fabric() -> Fabric {
    use PortType::{In, Out};
    let pip = |from, to| FabricPip {
        source: wire(from),
        destination: wire(to),
    };
    Fabric {
        tile_types: vec![FabricTileType {
            name: "LOGIC".to_owned(),
            wires: texts(&WIRES),
            pips: vec![
                pip("A0", "LA0"),
                pip("A1", "LA1"),
                pip("B0", "LB0"),
                pip("B1", "LB1"),
                pip("B0", "OUT"),
                pip("A0", "OUT"),
            ],
            bels: vec![
                lut_bel(
                    "SLOT_A",
                    &[
                        ("I0", "LA0", In),
                        ("I1", "LA1", In),
                        ("W0", "LB0", In),
                        ("O", "OA", Out),
                    ],
                ),
                lut_bel(
                    "SLOT_B",
                    &[("I0", "LB0", In), ("I1", "LB1", In), ("O", "OB", Out)],
                ),
            ],
        }],
        grid: vec![vec![0]],
        ..Fabric::default()
    }
}

fn section() -> DeviceSection {
    DeviceSection {
        luts: vec![LutType {
            bel_type: "LUT".to_owned(),
            inputs: texts(&["I0", "I1"]),
            output: "O".to_owned(),
            table: "INIT".to_owned(),
            lower_output: None,
            write_port: texts(&["W0"]),
            write_data: vec![],
            mode_attributes: vec![],
        }],
        tile_types: vec![TileType {
            chip_type: 0,
            sites: vec![Site {
                wires: wires(&["LA0", "LA1", "LB0", "LB1", "OA", "OB"]),
                variants: vec![],
            }],
            lut_inputs: vec![wires(&["A0", "A1"]), wires(&["B0", "B1"])],
            blocked_pips: vec![BLOCKED as u32],
            ..TileType::default()
        }],
        ..DeviceSection::default()
    }
}

#[rstest]
#[case::free(THROUGH_SLOT_B, None, true)]
#[case::slot_in_use(THROUGH_SLOT_B, Some(SLOT_B), false)]
#[case::slot_that_only_shares_write_addresses(THROUGH_SLOT_B, Some(SLOT_A), true)]
#[case::blocked(BLOCKED, None, false)]
fn a_net_passes_through_a_free_lut_slot(
    #[case] pip: i32,
    #[case] used: Option<i32>,
    #[case] available: bool,
) {
    let chip_data = ChipDb::from_bytes(&fabric().to_bytes(FormatVersion::V9)).expect("loads");
    let bytes = with_device_section(&chip_data, &section()).expect("the section fits");
    let mut ctx = Context::new(ChipDb::from_bytes(&bytes).expect("loads"));
    let site_router = SiteRouter::new(&ctx);
    ctx.set_site_router(Arc::new(site_router));
    if let Some(bel) = used {
        let cell = common::add_cell(&mut ctx, "lut", "LUT");
        assert!(ctx.bind_bel(BelId::new(0, bel), cell, PlaceStrength::Fixed));
    }
    assert_eq!(ctx.check_pip_avail(PipId::new(0, pip)), available);
}
