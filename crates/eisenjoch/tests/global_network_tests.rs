//! Global nets come from the chipdb's `BEL_FLAG_GLOBAL` and connectivity, never from
//! wire names. The example fabric's clock tree starts at pad `IO0` of tile (1, 0); its
//! generator flags no BEL global, so the tests flag `IO0` in a copy of the database.

use eisenjoch::chipdb::testutil::{Neighbours, RawRecords};
use eisenjoch::chipdb::{BelDataPod, BelId, ChipDb, WireId};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::netlist::PortType;
use eisenjoch::router::net::is_global_net;
use std::collections::HashSet;
use std::path::PathBuf;

fn example_bytes() -> Vec<u8> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/example.bin");
    std::fs::read(path).expect("example chipdb")
}

fn clock_pad(db: &ChipDb) -> BelId {
    db.bels()
        .find(|&b| {
            let loc = db.bel_loc(b);
            (loc.x, loc.y) == (1, 0) && db.bel_name(b) == "IO0"
        })
        .expect("the example fabric's clock pad")
}

/// The example chipdb with `IO0` at (1, 0) flagged as a global buffer. The root pointer at offset 0
/// is the chip info's file offset, and mapped addresses share its base.
fn chipdb_with_global_pad() -> ChipDb {
    let mut bytes = example_bytes();
    let plain = ChipDb::from_bytes(&bytes).expect("example chipdb loads");
    let root = i32::from_le_bytes(bytes[0..4].try_into().expect("four bytes")) as usize;
    let base = std::ptr::from_ref(plain.chip_info()) as usize - root;
    let bel = std::ptr::from_ref::<BelDataPod>(plain.bel_info(clock_pad(&plain))) as usize;
    let flags_at = bel - base + std::mem::offset_of!(BelDataPod, flags);
    let flags = plain.bel_info(clock_pad(&plain)).flags | BelDataPod::FLAG_GLOBAL;
    bytes[flags_at..flags_at + 4].copy_from_slice(&flags.to_le_bytes());
    ChipDb::from_bytes(&bytes).expect("patched chipdb loads")
}

#[test]
fn unflagged_chipdb_has_no_global_network() {
    let db = ChipDb::from_bytes(&example_bytes()).expect("example chipdb loads");
    assert!(db.bels().all(|b| !db.bel_is_global(b)));
    assert!(db.global_network().is_empty());
}

/// BEL data is per tile type, so the flag marks `IO0` in every tile of the pad's type, as an arch's
/// generator does for its global buffers.
#[test]
fn global_network_is_what_only_global_buffers_drive() {
    let db = chipdb_with_global_pad();
    let pad = clock_pad(&db);
    assert!(db.bel_is_global(pad));
    let flagged: Vec<BelId> = db.bels().filter(|&b| db.bel_is_global(b)).collect();
    assert!(flagged.len() > 1);
    for &b in &flagged {
        assert_eq!(db.tile_type_index(b.tile()), db.tile_type_index(pad.tile()));
        assert_eq!(db.bel_name(b), "IO0");
    }

    let net = db.global_network();
    let seed = db
        .bel_info(pad)
        .pins
        .get()
        .iter()
        .map(|p| db.bel_pin_fields(p))
        .find(|&(_, _, dir)| dir == PortType::Out as i32)
        .map(|(_, w, _)| db.canonical_wire(WireId::new(pad.tile(), w)))
        .expect("the pad has an output");
    assert!(net.contains(&seed));

    let mut tiles: HashSet<i32> = HashSet::new();
    for &wire in net {
        db.node_members_cb(wire, |member| {
            tiles.insert(member.tile());
        });
    }
    assert!(
        tiles.len() > 10,
        "the clock tree spans only {} tiles",
        tiles.len()
    );

    let graph = db.routing_graph();
    let driven_from_outside = |wire| {
        let mut drivers = graph.uphill_of(wire).map(|arc| graph.wire(arc.node));
        drivers.any(|driver| !net.contains(&driver))
    };
    for &w in net {
        assert!(
            w == seed || !driven_from_outside(w),
            "{w} driven from outside"
        );
        for dst in graph.downhill_of(w).map(|arc| graph.wire(arc.node)) {
            assert!(
                net.contains(&dst) || driven_from_outside(dst),
                "{dst} is only driven by the network but left out"
            );
        }
    }
}

#[test]
fn a_net_driven_by_a_global_buffer_is_global() {
    let mut ctx = Context::new(chipdb_with_global_pad());
    let pad = clock_pad(ctx.chipdb());
    assert!(ctx.bel_global_buf(pad));

    let cell = ctx.design.add_cell(ctx.id("clk_buf"), ctx.id("IOB"));
    let net = ctx.design.add_net(ctx.id("clk"));
    let port = ctx.id("O");
    ctx.design.cell_edit(cell).add_port(port, PortType::Out);
    ctx.design
        .cell_edit(cell)
        .set_port_net(port, Some(net), None);
    ctx.design.net_edit(net).set_driver(cell, port);
    assert!(
        !is_global_net(&ctx, net),
        "an unplaced driver is not on a global buffer"
    );
    assert!(ctx.bind_bel(pad, cell, PlaceStrength::Strong));
    assert!(is_global_net(&ctx, net));
}
