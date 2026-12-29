use std::collections::HashSet;

use eisenjoch_db::chipdb::{BelId, PipId, WireId};
use eisenjoch_db::common::{IdStringPool, PlaceStrength};
use eisenjoch_db::netlist::{
    CellId, CellInfo, CellPin, Cluster, Design, NetId, NetInfo, PortType, Property,
};

#[test]
fn ids_compare_hash_and_print_by_their_raw_value() {
    assert_eq!(CellId::NONE.raw(), u32::MAX);
    assert!(CellId::NONE.is_none() && !CellId::NONE.is_some());
    assert!(CellId::from_raw(0).is_some() && !CellId::from_raw(0).is_none());
    assert_eq!(HashSet::from([1, 1, 2].map(CellId::from_raw)).len(), 2);
    assert_eq!(format!("{:?}", CellId::from_raw(42)), "CellId(42)");

    assert_eq!(NetId::NONE.raw(), u32::MAX);
    assert!(NetId::NONE.is_none() && !NetId::NONE.is_some());
    assert!(NetId::from_raw(0).is_some() && !NetId::from_raw(0).is_none());
    assert_eq!(HashSet::from([10, 10, 20].map(NetId::from_raw)).len(), 2);
    assert_eq!(format!("{:?}", NetId::from_raw(99)), "NetId(99)");
}

#[test]
fn a_cell_pin_is_connected_when_it_names_a_cell_and_a_port() {
    let port = IdStringPool::new().intern("A");
    let pin = CellPin::new(CellId::from_raw(0), port);
    assert!(pin.is_connected());
    assert_eq!((pin.cell, pin.port), (CellId::from_raw(0), port));

    assert!(!CellPin::INVALID.is_connected());
    assert!(CellPin::INVALID.cell.is_none());
    assert!(CellPin::INVALID.port.is_empty());
}

#[test]
fn a_new_cell_is_alive_and_otherwise_unset() {
    let pool = IdStringPool::new();
    let (name, cell_type) = (pool.intern("lut0"), pool.intern("LUT6"));
    let cell = CellInfo::new(name, cell_type);

    assert_eq!((cell.name, cell.cell_type), (name, cell_type));
    assert_eq!(cell.num_ports(), 0);
    assert!(cell.attrs.is_empty());
    assert!(cell.params.is_empty());
    assert_eq!(cell.bel, None);
    assert_eq!(cell.bel_strength, PlaceStrength::None);
    assert_eq!(cell.cluster, None);
    assert_eq!(cell.region, None);
    assert!(cell.alive);
    assert!(cell.port_data(pool.intern("Z")).is_none());
}

#[test]
fn the_first_type_of_a_port_stays() {
    let pool = IdStringPool::new();
    let (d, q) = (pool.intern("D"), pool.intern("Q"));
    let mut cell = CellInfo::new(pool.intern("ff0"), pool.intern("FDRE"));

    cell.add_port(d, PortType::In);
    cell.add_port(q, PortType::Out);
    cell.add_port(d, PortType::Out);

    assert_eq!(cell.num_ports(), 2);
    assert_eq!(cell.port_type(d), Some(PortType::In));
    assert_eq!(cell.port_type(q), Some(PortType::Out));
}

#[test]
fn a_new_net_is_alive_and_otherwise_unset() {
    let name = IdStringPool::new().intern("net0");
    let net = NetInfo::new(name);

    assert_eq!(net.name, name);
    assert!(!net.has_driver());
    assert_eq!(net.num_users(), 0);
    assert!(net.attrs.is_empty());
    assert!(net.wires.is_empty());
    assert_eq!(net.clock_constraint, 0);
    assert_eq!(net.region, None);
    assert!(net.alive);
}

#[test]
fn a_new_design_is_empty() {
    for design in [Design::new(), Design::default()] {
        assert!(design.is_empty());
        assert_eq!((design.num_cells(), design.num_nets()), (0, 0));
        assert!(design.top_module.is_empty());
    }
}

#[test]
fn cells_and_nets_take_consecutive_slots_and_are_found_by_name() {
    const COUNT: u32 = 1000;
    let pool = IdStringPool::new();
    let lut = pool.intern("LUT6");
    let mut design = Design::new();

    for i in 0..COUNT {
        let cell_name = pool.intern(&format!("cell_{i}"));
        let cell = design.add_cell(cell_name, lut);
        assert_eq!(cell, CellId::from_raw(i));
        assert_eq!(design.cell_by_name(cell_name), Some(cell));
        assert_eq!(design.cell(cell).name, cell_name);
        assert_eq!(design.cell(cell).cell_type, lut);

        let net_name = pool.intern(&format!("net_{i}"));
        let net = design.add_net(net_name);
        assert_eq!(net, NetId::from_raw(i));
        assert_eq!(design.net_by_name(net_name), Some(net));
        assert_eq!(design.net(net).name, net_name);
    }

    assert!(!design.is_empty());
    assert_eq!(design.num_cells(), COUNT as usize);
    assert_eq!(design.num_nets(), COUNT as usize);
    assert_eq!(design.cell_by_name(pool.intern("missing")), None);
    assert_eq!(design.net_by_name(pool.intern("missing")), None);
}

#[test]
#[should_panic(expected = "cell already exists")]
fn a_second_cell_of_one_name_panics() {
    let name = IdStringPool::new().intern("dup");
    let mut design = Design::new();
    design.add_cell(name, name);
    design.add_cell(name, name);
}

#[test]
#[should_panic(expected = "net already exists")]
fn a_second_net_of_one_name_panics() {
    let name = IdStringPool::new().intern("dup");
    let mut design = Design::new();
    design.add_net(name);
    design.add_net(name);
}

#[test]
fn removing_a_cell_keeps_the_other_ids_and_reuses_its_slot() {
    let pool = IdStringPool::new();
    let names = ["a", "b", "c"].map(|name| pool.intern(name));
    let mut design = Design::new();
    let [a, b, c] = names.map(|name| design.add_cell(name, pool.intern("T")));

    design.remove_cell(pool.intern("ghost"));
    design.remove_cell(names[1]);

    assert_eq!(design.cell_by_name(names[1]), None);
    assert_eq!(design.iter_cell_indices().collect::<Vec<_>>(), [a, c]);
    assert_eq!(design.cell(a).name, names[0]);
    assert_eq!(design.cell(c).name, names[2]);

    let reused = design.add_cell(names[1], pool.intern("FDRE"));
    assert_ne!(reused, b);
    assert_eq!(reused.slot(), b.slot());
    assert!(design.cell(reused).alive);
    assert_eq!(design.cell(reused).cell_type, pool.intern("FDRE"));
}

#[test]
fn removing_a_net_keeps_the_other_ids_and_reuses_its_slot() {
    let pool = IdStringPool::new();
    let names = ["a", "b", "c"].map(|name| pool.intern(name));
    let mut design = Design::new();
    let [a, b, c] = names.map(|name| design.add_net(name));

    design.remove_net(pool.intern("ghost"));
    design.remove_net(names[1]);

    assert_eq!(design.net_by_name(names[1]), None);
    assert_eq!(design.iter_net_indices().collect::<Vec<_>>(), [a, c]);
    assert_eq!(design.net(a).name, names[0]);
    assert_eq!(design.net(c).name, names[2]);

    let reused = design.add_net(names[1]);
    assert_ne!(reused, b);
    assert_eq!(reused.slot(), b.slot());
    assert!(design.net(reused).alive);
}

#[test]
fn a_cell_editor_sets_the_fields_of_its_cell() {
    let pool = IdStringPool::new();
    let (init, loc) = (pool.intern("INIT"), pool.intern("LOC"));
    let mut design = Design::new();
    let id = design.add_cell(pool.intern("placed"), pool.intern("LUT6"));

    design
        .cell_edit(id)
        .set_bel(Some(BelId::new(3, 7)), PlaceStrength::User)
        .set_region(Some(42))
        .set_param(init, Property::bit_vector("1010"))
        .set_attr(loc, Property::string("SLICE_X0Y0"));

    let cell = design.cell(id);
    let bel = cell.bel.expect("the editor set a BEL");
    assert_eq!((bel.tile(), bel.index()), (3, 7));
    assert_eq!(cell.bel_strength, PlaceStrength::User);
    assert_eq!(cell.region, Some(42));
    assert_eq!(cell.params[&init].as_int(), Some(0b1010));
    assert_eq!(cell.attrs[&loc].as_str(), "SLICE_X0Y0");
}

#[test]
fn a_net_editor_sets_the_fields_of_its_net() {
    let pool = IdStringPool::new();
    let src = pool.intern("SRC");
    let mut design = Design::new();
    let id = design.add_net(pool.intern("net0"));

    design
        .net_edit(id)
        .set_clock_constraint(5000)
        .set_region(Some(3))
        .set_attr(src, Property::string("module.v:42"));
    assert_eq!(design.net(id).clock_constraint, 5000);
    assert_eq!(design.net(id).region, Some(3));
    assert_eq!(design.net(id).attrs[&src].as_str(), "module.v:42");

    design
        .net_edit(id)
        .set_driver(CellId::from_raw(0), pool.intern("Q"));
    assert!(design.net(id).has_driver());
    design.net_edit(id).clear_driver();
    assert!(!design.net(id).has_driver());
}

#[test]
fn a_net_connects_its_driver_to_its_user() {
    let pool = IdStringPool::new();
    let (q, a) = (pool.intern("Q"), pool.intern("A"));
    let mut design = Design::new();
    let driver = design.add_cell(pool.intern("driver"), pool.intern("OBUF"));
    let user = design.add_cell(pool.intern("user"), pool.intern("IBUF"));
    let net = design.add_net(pool.intern("wire0"));

    design.net_edit(net).set_driver(driver, q);
    let user_idx = design.net_edit(net).add_user(user, a);
    design
        .cell_edit(driver)
        .add_port(q, PortType::Out)
        .set_port_net(q, Some(net), None);
    design
        .cell_edit(user)
        .add_port(a, PortType::In)
        .set_port_net(a, Some(net), Some(user_idx));

    assert_eq!(design.net(net).driver(), Some(CellPin::new(driver, q)));
    assert_eq!(design.net(net).num_users(), 1);
    assert_eq!(design.net(net).users(), [CellPin::new(user, a)]);
    assert_eq!(design.cell(driver).port_net(q), Some(net));
    assert_eq!(design.cell(user).port_net(a), Some(net));
    assert_eq!(design.cell(user).port_user_idx(a), Some(0));
}

#[test]
fn a_net_holds_the_pip_and_strength_of_each_routed_wire() {
    let pool = IdStringPool::new();
    let mut design = Design::new();
    let id = design.add_net(pool.intern("routed"));
    let route = [(0, 0, 10), (0, 1, 11), (1, 0, 20), (1, 1, 21), (2, 5, 50)]
        .map(|(tile, wire, pip)| (WireId::new(tile, wire), PipId::new(tile, pip)));

    for (wire, pip) in route {
        design
            .net_edit(id)
            .add_wire(wire, Some(pip), PlaceStrength::Placer);
    }

    let wires = &design.net(id).wires;
    assert_eq!(wires.len(), route.len());
    for (wire, pip) in route {
        assert_eq!(wires[&wire].pip, Some(pip));
        assert_eq!(wires[&wire].strength, PlaceStrength::Placer);
    }
}

#[test]
fn a_cluster_holds_its_root_and_each_member_once() {
    let [root, first, second] = [0, 1, 2].map(CellId::from_raw);
    let mut cluster = Cluster::new(root);

    for member in [first, second, first] {
        cluster.add_member(member);
    }

    assert_eq!(cluster.members, [root, first, second]);
}
