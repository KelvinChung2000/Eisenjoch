//! Tests of the packer for BEL netlists, on a column of tiles with dedicated connections.

use std::sync::Arc;

use himbaechel_fixtures::chain_column;
use rstest::{fixture, rstest};

use super::bel_netlist::{choose_bel_types, direct_pads, remove_feed_throughs};
use super::bel_pins::name_ports_as_pins;
use super::clusters::cluster_by_connections;
use super::connections::Connections;
use super::helpers::connect_port;
use super::passes::CellTypePort;
use super::PackerError;
use crate::chipdb::{BelId, ChipDb, FormatVersion, Loc};
use crate::common::PlaceStrength;
use crate::context::{BelPin, Context, ModeRules};
use crate::netlist::{CellId, PortType, Property};

const DRIVES: PortType = PortType::Out;
const READS: PortType = PortType::In;

struct Netlist {
    ctx: Context,
}

#[fixture]
fn netlist() -> Netlist {
    let bytes = chain_column::file(FormatVersion::V6);
    let mut ctx = Context::new(ChipDb::from_bytes(&bytes).expect("the fabric loads"));
    ctx.populate_bel_buckets();
    Netlist { ctx }
}

impl Netlist {
    fn cell(&mut self, name: &str, cell_type: &str, ports: &[(&str, PortType, &str)]) -> CellId {
        let (cell_name, cell_type) = (self.ctx.id(name), self.ctx.id(cell_type));
        let cell = self.ctx.design.add_cell(cell_name, cell_type);
        for &(port, direction, net) in ports {
            let (port, net) = (self.ctx.id(port), self.ctx.id(net));
            let net = match self.ctx.design.net_by_name(net) {
                Some(net) => net,
                None => self.ctx.design.add_net(net),
            };
            self.ctx.design.cell_edit(cell).add_port(port, direction);
            connect_port(&mut self.ctx, cell, port, net);
        }
        cell
    }

    fn attribute(&mut self, cell: CellId, name: &str, value: &str) {
        let name = self.ctx.id(name);
        let mut cell = self.ctx.design.cell_edit(cell);
        cell.set_attr(name, Property::string(value));
    }

    /// A chain of `length` cells, each with a LUT on `S`.
    fn chain(&mut self, length: usize) -> Vec<[CellId; 2]> {
        let stage = |index: usize| {
            let (carry, select) = (format!("carry{index}"), format!("select{index}"));
            let ahead = index.checked_sub(1).map(|index| format!("carry{index}"));
            let mut ports = vec![("CO", DRIVES, carry.as_str()), ("S", READS, &select)];
            ports.extend(ahead.as_deref().map(|ahead| ("CI", READS, ahead)));
            let chain = self.cell(&format!("chain{index}"), "CHAIN", &ports);
            let lut = self.cell(&format!("lut{index}"), "LUT", &[("O", DRIVES, &select)]);
            [chain, lut]
        };
        (0..length).map(stage).collect()
    }

    fn type_port(&self, cell_type: &str, port: &str) -> CellTypePort {
        CellTypePort::new(self.ctx.id(cell_type), self.ctx.id(port))
    }

    fn bel(&self, x: i32, y: i32, z: i32) -> BelId {
        let bel = self.ctx.bel_by_location(Loc { x, y, z });
        bel.expect("the column has the BEL")
    }

    fn offset(&self, cell: CellId) -> [i32; 3] {
        let Loc { x, y, z } = self.ctx.cluster_offset(cell);
        [x, y, z]
    }

    fn net_of(&self, cell: CellId, port: &str) -> String {
        let net = self.ctx.design.cell(cell).port_net(self.ctx.id(port));
        let net = self.ctx.design.net(net.expect("the port has a net"));
        self.ctx.name_of(net.name).to_owned()
    }
}

#[rstest]
#[case::carry("CHAIN", "CI", Some(("CHAIN.CO", false)))]
#[case::routed_in_the_last_tile("CHAIN", "S", Some(("LUT.O", true)))]
#[case::routed("LUT", "I0", None)]
#[case::routed_and_beside_a_lut("FF", "D", None)]
fn a_pin_is_dedicated_when_the_routing_cannot_reach_it(
    netlist: Netlist,
    #[case] cell_type: &str,
    #[case] port: &str,
    #[case] expected: Option<(&str, bool)>,
) {
    let user = netlist.type_port(cell_type, port);
    let found = Connections::default().dedicated(&netlist.ctx, user);
    let found = found.map(|pin| (pin.driver_names(&netlist.ctx), pin.is_routed_elsewhere));
    let expected = expected.map(|(name, routed)| (vec![name.to_owned()], routed));
    assert_eq!(found, expected);
}

#[rstest]
#[case::flip_flop_beside_the_lut("FF", "D", &[2])]
#[case::carry_beside_the_lut("CHAIN", "S", &[1])]
#[case::only_through_the_routing("LUT", "I0", &[])]
fn a_local_step_is_the_distance_inside_a_tile(
    netlist: Netlist,
    #[case] cell_type: &str,
    #[case] port: &str,
    #[case] expected: &[i32],
) {
    let user = netlist.type_port(cell_type, port);
    let driver = netlist.type_port("LUT", "O");
    let steps = Connections::default().local_steps(&netlist.ctx, user, driver);
    assert_eq!(steps, expected);
}

#[rstest]
fn the_nearest_of_the_bels_on_one_wire_is_the_other_end(netlist: Netlist) {
    let user = netlist.type_port("PAD", "P");
    let pads = Connections::default().dedicated(&netlist.ctx, user);
    let buffer = BelPin::new(netlist.bel(0, 3, 6), netlist.ctx.id("O"));
    let pads = pads.expect("only the buffer drives the pad");
    assert_eq!(pads.user(buffer), Some(netlist.bel(0, 3, 5)));
}

#[rstest]
fn dedicated_connections_make_one_cluster(mut netlist: Netlist) {
    let chain = netlist.chain(3);
    let flip_flop = netlist.cell("ff", "FF", &[("D", READS, "select1")]);
    let routed = netlist.cell("other", "FF", &[("D", READS, "carry2")]);
    cluster_by_connections(&mut netlist.ctx).expect("the column holds the chain");
    for (row, &[carry, lut]) in (0..).zip(&chain) {
        assert_eq!(netlist.offset(carry), [0, row, 0]);
        assert_eq!(netlist.offset(lut), [0, row, -1]);
    }
    assert_eq!(netlist.offset(flip_flop), [0, 1, 1]);
    assert_eq!(netlist.ctx.design.cell(routed).cluster, None);
}

#[rstest]
#[case::carry_from_a_lut("CI", Some("Port CI of cell user takes its signal only from CHAIN.CO"))]
#[case::routed_on_another_bel("S", None)]
fn a_dedicated_pin_refuses_another_driver(
    mut netlist: Netlist,
    #[case] port: &str,
    #[case] expected: Option<&str>,
) {
    netlist.cell("ff", "FF", &[("Q", DRIVES, "net")]);
    netlist.cell("user", "CHAIN", &[(port, READS, "net")]);
    let error = cluster_by_connections(&mut netlist.ctx).err();
    let error = error.map(|error| error.to_string());
    match expected {
        Some(expected) => assert!(error.is_some_and(|error| error.starts_with(expected))),
        None => assert_eq!(error, None),
    }
}

#[rstest]
#[case::longer_than_the_column(chain_column::TILES + 1, true, "no place")]
#[case::against_the_site_rules(2, false, "refuse")]
fn a_cluster_without_a_legal_place_is_an_error(
    mut netlist: Netlist,
    #[case] length: usize,
    #[case] is_legal: bool,
    #[case] expected: &str,
) {
    netlist.chain(length);
    let check = Arc::new(move |_: &Context, _| is_legal);
    netlist.ctx.set_validity_check(check);
    let error = cluster_by_connections(&mut netlist.ctx).expect_err("the chain has no place");
    assert!(error.to_string().contains(expected), "{error}");
}

#[rstest]
#[case::same_kind("LUT", "a", 1, 1)]
#[case::one_driver_for_two("LUT", "a", 2, 1)]
#[case::other_type("FF", "a", 1, 0)]
#[case::other_attribute("LUT", "b", 1, 0)]
fn a_driver_of_the_same_kind_replaces_a_feed_through(
    mut netlist: Netlist,
    #[case] driver_type: &str,
    #[case] setting: &str,
    #[case] feed_throughs: usize,
    #[case] removed: usize,
) {
    let driver = netlist.cell("driver", driver_type, &[("O", DRIVES, "source")]);
    netlist.attribute(driver, "SETTING", setting);
    let mut users = Vec::new();
    for index in 0..feed_throughs {
        let through = format!("through{index}");
        let ports = [("I0", READS, "source"), ("O", DRIVES, through.as_str())];
        let cell = netlist.cell(&through, "LUT", &ports);
        netlist.attribute(cell, "SETTING", "a");
        netlist.attribute(cell, "FEED_THROUGH", "1");
        let user = netlist.cell(&format!("chain{index}"), "CHAIN", &[("S", READS, &through)]);
        users.push(user);
    }
    assert_eq!(remove_feed_throughs(&mut netlist.ctx), removed);
    let direct = users
        .iter()
        .filter(|&&user| netlist.net_of(user, "S") == "source");
    assert_eq!(direct.count(), removed);
}

#[rstest]
#[case::first_of_the_device("IOB33 PAD BUFFER", Ok("PAD"))]
#[case::none("IOB33 IOB18", Err("Cell pad fits the BEL types `IOB33 IOB18`"))]
fn a_cell_takes_the_first_bel_type_of_the_device(
    mut netlist: Netlist,
    #[case] types: &str,
    #[case] expected: Result<&str, &str>,
) {
    let cell = netlist.cell("pad", "ANY", &[]);
    netlist.attribute(cell, "BEL_TYPES", types);
    let chosen = choose_bel_types(&mut netlist.ctx).map_err(|error: PackerError| error.to_string());
    match (chosen, expected) {
        (Ok(()), Ok(bel_type)) => assert_eq!(netlist.ctx.cell(cell).cell_type(), bel_type),
        (Err(error), Err(expected)) => assert!(error.starts_with(expected), "{error}"),
        (chosen, _) => panic!("{chosen:?}"),
    }
}

#[rstest]
#[case::bit_of_a_bus("I[0]", "I0")]
#[case::no_such_pin("I[7]", "I[7]")]
fn a_bus_bit_takes_the_name_of_its_pin(
    mut netlist: Netlist,
    #[case] port: &str,
    #[case] expected: &str,
) {
    let cell = netlist.cell("lut", "LUT", &[(port, READS, "net")]);
    name_ports_as_pins(&mut netlist.ctx);
    let ports = netlist.ctx.design.cell(cell).ports().keys();
    let ports: Vec<&str> = ports.map(|&port| netlist.ctx.name_of(port)).collect();
    assert_eq!(ports, [expected]);
}

#[rstest]
#[case::input("LUT", "I0", READS, "pad")]
#[case::output("BUFFER", "O", DRIVES, "other")]
fn a_pad_drives_a_net_without_another_driver(
    mut netlist: Netlist,
    #[case] cell_type: &str,
    #[case] port: &str,
    #[case] direction: PortType,
    #[case] expected: &str,
) {
    netlist.cell("pad", "PAD", &[("P", READS, "net")]);
    netlist.cell("other", cell_type, &[(port, direction, "net")]);
    direct_pads(&mut netlist.ctx);
    let net = netlist.ctx.design.net_by_name(netlist.ctx.id("net"));
    let driver = netlist.ctx.design.net(net.expect("the net stays")).driver();
    let driver = driver.expect("the net has a driver");
    assert_eq!(netlist.ctx.cell(driver.cell).name(), expected);
}

#[rstest]
#[case::same_edge("MODE_C", ["rise", "rise"], true)]
#[case::other_edge("MODE_C", ["rise", "fall"], false)]
#[case::other_edge_on_another_wire("MODE_D", ["rise", "fall"], true)]
#[case::other_mode_of_the_tile("TILE_MODE", ["wide", "narrow"], false)]
fn cells_on_one_wire_or_tile_agree_on_their_mode(
    mut netlist: Netlist,
    #[case] mode: &str,
    #[case] values: [&str; 2],
    #[case] is_valid: bool,
) {
    let cells = ["first", "second"].map(|name| netlist.cell(name, "FF", &[]));
    for (cell, value) in cells.into_iter().zip(values) {
        netlist.attribute(cell, mode, value);
    }
    let bels = [2, 3].map(|z| netlist.bel(0, 0, z));
    let rules = ModeRules::new(&netlist.ctx);
    for (cell, bel) in cells.into_iter().zip(bels) {
        netlist.ctx.bind_bel(bel, cell, PlaceStrength::Weak);
    }
    assert!(bels
        .iter()
        .all(|&bel| rules.is_valid(&netlist.ctx, bel) == is_valid));
}
