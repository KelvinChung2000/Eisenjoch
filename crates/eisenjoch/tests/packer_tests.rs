//! Integration tests for the packer module (public API only).

mod common;

use eisenjoch::packer::{pack, PackerError};
use eisenjoch::plugin::{PackerPlugin, PluginContext, PluginError};

#[test]
fn packer_error_generic_display() {
    let err = PackerError::Generic("something broke".into());
    assert_eq!(err.to_string(), "Packer error: something broke");
}

#[test]
fn packer_error_unsupported_cell_type_display() {
    let err = PackerError::UnsupportedCellType("WEIRD_CELL".into());
    assert_eq!(err.to_string(), "Unsupported cell type: WEIRD_CELL");
}

#[test]
fn packer_error_plugin_display() {
    let plugin_err = PluginError::Generic("plugin broke".into());
    let err = PackerError::Plugin(plugin_err);
    assert_eq!(err.to_string(), "Plugin error: plugin broke");
}

#[test]
fn packer_error_from_plugin_error() {
    let plugin_err = PluginError::Generic("test".into());
    let packer_err: PackerError = plugin_err.into();
    match packer_err {
        PackerError::Plugin(_) => {}
        other => panic!("Expected Plugin variant, got {:?}", other),
    }
}

struct TrackingPacker {
    called: bool,
}

impl TrackingPacker {
    fn new() -> Self {
        Self { called: false }
    }
}

impl PackerPlugin for TrackingPacker {
    fn pack(&mut self, _ctx: &mut PluginContext) -> Result<(), PluginError> {
        self.called = true;
        Ok(())
    }
}

struct FailingPacker;

impl PackerPlugin for FailingPacker {
    fn pack(&mut self, _ctx: &mut PluginContext) -> Result<(), PluginError> {
        Err(PluginError::Generic("intentional failure".into()))
    }
}

#[test]
fn pack_delegates_to_plugin() {
    let mut ctx = common::make_context();
    let mut packer = TrackingPacker::new();
    let result = pack(&mut ctx, Some(&mut packer));
    assert!(result.is_ok());
    assert!(packer.called);
}

#[test]
fn pack_plugin_error_is_propagated() {
    let mut ctx = common::make_context();
    let mut packer = FailingPacker;
    let result = pack(&mut ctx, Some(&mut packer));
    assert!(result.is_err());
    match result.unwrap_err() {
        PackerError::Plugin(_) => {}
        other => panic!("Expected Plugin variant, got {:?}", other),
    }
}

#[test]
fn pack_without_plugin_uses_default() {
    let mut ctx = common::make_context();
    let result = pack(&mut ctx, None);
    assert!(result.is_ok());
}

#[test]
fn full_pack_default_on_empty_design() {
    let mut ctx = common::make_context();
    assert!(eisenjoch::packer::pack_default(&mut ctx).is_ok());
}

#[test]
fn full_pack_default_on_example_chipdb() {
    let mut ctx = common::make_example_context();
    assert!(eisenjoch::packer::pack_default(&mut ctx).is_ok());
}

// remove_nextpnr_iobs deletes the IO pseudo-cells when synthesis already inserted real
// IO buffers; pack_io instead remaps them onto IOB bels.

use eisenjoch::context::Context;
use eisenjoch::netlist::{CellId, CellPin, PortType};
use eisenjoch::packer::passes::{constrain_cell_pairs, remove_nextpnr_iobs, CellTypePort};

/// Build `pseudo -> real` (input side) or `real -> pseudo` (output side),
/// returning (pseudo cell, real cell, net, index of the user slot if any).
fn wire_pseudo_iob(
    ctx: &mut Context,
    pseudo_type: &str,
    pseudo_port: &str,
    pseudo_drives: bool,
) -> (
    eisenjoch::netlist::CellId,
    eisenjoch::netlist::CellId,
    eisenjoch::netlist::NetId,
    Option<u32>,
) {
    let (pt, pp) = (ctx.id(pseudo_type), ctx.id(pseudo_port));
    let (rt, rp) = (ctx.id("INBUF"), ctx.id("PAD"));
    let net = ctx.design.add_net(ctx.id("pad_net"));

    let pseudo = ctx.design.add_cell(ctx.id("$io$pad"), pt);
    let real = ctx.design.add_cell(ctx.id("real_buf"), rt);

    if pseudo_drives {
        ctx.design
            .cell_edit(pseudo)
            .add_port(pp, PortType::Out)
            .set_port_net(pp, Some(net), None);
        ctx.design.net_edit(net).set_driver(pseudo, pp);
        let u = ctx.design.net_edit(net).add_user(real, rp);
        ctx.design
            .cell_edit(real)
            .add_port(rp, PortType::In)
            .set_port_net(rp, Some(net), Some(u));
        (pseudo, real, net, None)
    } else {
        ctx.design
            .cell_edit(real)
            .add_port(rp, PortType::Out)
            .set_port_net(rp, Some(net), None);
        ctx.design.net_edit(net).set_driver(real, rp);
        let u = ctx.design.net_edit(net).add_user(pseudo, pp);
        ctx.design
            .cell_edit(pseudo)
            .add_port(pp, PortType::In)
            .set_port_net(pp, Some(net), Some(u));
        (pseudo, real, net, Some(u))
    }
}

#[test]
fn remove_nextpnr_iobs_trims_every_pseudo_type() {
    let cases = [
        ("$nextpnr_IBUF", "O", true),
        ("$nextpnr_OBUF", "I", false),
        ("$nextpnr_IOBUF", "IO", false),
    ];

    for (ty, port, pseudo_drives_pad_net) in cases {
        let mut ctx = common::make_context();
        let (pseudo, real, net, user) = wire_pseudo_iob(&mut ctx, ty, port, pseudo_drives_pad_net);

        assert_eq!(
            remove_nextpnr_iobs(&mut ctx).unwrap(),
            1,
            "{ty} should be trimmed"
        );
        assert!(!ctx.design.cell(pseudo).alive, "{ty} cell must be dead");
        assert!(
            ctx.design.cell(real).alive,
            "{ty}: the real buffer must survive"
        );

        if pseudo_drives_pad_net {
            assert!(
                ctx.design
                    .net(net)
                    .driver()
                    .is_none_or(|d| d.cell != pseudo),
                "{ty}: the pad net must no longer be driven by the pseudo-cell"
            );
        } else {
            let u = user.expect("sink case records a user slot");
            assert_eq!(
                ctx.design.net(net).users()[u as usize],
                CellPin::INVALID,
                "{ty}: the pseudo-cell's user slot must be invalidated"
            );
            assert_eq!(
                ctx.design.net(net).driver().map(|d| d.cell),
                Some(real),
                "{ty}: the real driver must be untouched"
            );
        }
    }
}

#[test]
fn remove_nextpnr_iobs_is_idempotent() {
    let mut ctx = common::make_context();
    wire_pseudo_iob(&mut ctx, "$nextpnr_IBUF", "O", true);
    assert_eq!(remove_nextpnr_iobs(&mut ctx).unwrap(), 1);
    assert_eq!(
        remove_nextpnr_iobs(&mut ctx).unwrap(),
        0,
        "a second pass must find nothing left to trim"
    );
}

#[test]
fn remove_nextpnr_iobs_leaves_real_cells_alone() {
    let mut ctx = common::make_context();
    let lut = ctx.design.add_cell(ctx.id("lut0"), ctx.id("LUT4"));
    assert_eq!(remove_nextpnr_iobs(&mut ctx).unwrap(), 0);
    assert!(ctx.design.cell(lut).alive);
}

/// Build `LUT4.F -> net -> DFF.D`, with `extra_sinks` further DFFs on the net.
/// Returns (lut, first dff).
fn wire_lut_ff(ctx: &mut Context, extra_sinks: usize) -> (CellId, CellId) {
    let (lut4, dff) = (ctx.id("LUT4"), ctx.id("DFF"));
    let (f, d) = (ctx.id("F"), ctx.id("D"));
    let net = ctx.design.add_net(ctx.id("lut_out"));

    let lut = ctx.design.add_cell(ctx.id("lut"), lut4);
    ctx.design
        .cell_edit(lut)
        .add_port(f, PortType::Out)
        .set_port_net(f, Some(net), None);
    ctx.design.net_edit(net).set_driver(lut, f);

    let mut first = None;
    for i in 0..=extra_sinks {
        let ff = ctx.design.add_cell(ctx.id(&format!("ff{i}")), dff);
        let u = ctx.design.net_edit(net).add_user(ff, d);
        ctx.design
            .cell_edit(ff)
            .add_port(d, PortType::In)
            .set_port_net(d, Some(net), Some(u));
        first.get_or_insert(ff);
    }
    (lut, first.expect("at least one sink"))
}

fn lutff_ports(ctx: &Context) -> (Vec<CellTypePort>, Vec<CellTypePort>) {
    (
        vec![CellTypePort::new(ctx.id("LUT4"), ctx.id("F"))],
        vec![CellTypePort::new(ctx.id("DFF"), ctx.id("D"))],
    )
}

#[test]
fn constrain_cell_pairs_respects_fanout_and_prior_clusters() {
    let cases = [
        (0, false, false, 1), // the ordinary case
        (1, false, false, 0), // fanout 2 with allow_fanout=false -> skipped
        (1, true, false, 1),  // ... same net, but fanout permitted
        (0, false, true, 0),  // FF already clustered -> left alone
    ];

    for (extra_sinks, allow_fanout, precluster_ff, expected_pairs) in cases {
        let label = format!(
            "extra_sinks={extra_sinks} fanout={allow_fanout} precluster_ff={precluster_ff}"
        );
        let mut ctx = common::make_context();
        let (lut, ff) = wire_lut_ff(&mut ctx, extra_sinks);
        if precluster_ff {
            ctx.design.cell_edit(ff).set_cluster(Some(ff));
        }
        let (src, sink) = lutff_ports(&ctx);

        let n = constrain_cell_pairs(&mut ctx, &src, &sink, 1, allow_fanout);
        assert_eq!(n, expected_pairs, "{label}: pair count");

        if expected_pairs == 1 {
            assert_eq!(
                ctx.design.cell(lut).cluster,
                Some(lut),
                "{label}: root points at itself"
            );
            assert_eq!(
                ctx.design.cell(ff).cluster,
                Some(lut),
                "{label}: child points at root"
            );
            assert_eq!(ctx.design.cell(ff).constr_z, 1, "{label}: delta_z applied");
            assert!(
                !ctx.design.cell(ff).constr_abs_z,
                "{label}: delta_z is relative"
            );
            assert_eq!(
                ctx.design.clusters[&lut].constr_children,
                vec![ff],
                "{label}: child registered on the cluster"
            );
        } else if !precluster_ff {
            assert!(
                ctx.design.cell(lut).cluster.is_none(),
                "{label}: root left free"
            );
        }
    }
}

#[test]
fn constrain_cell_pairs_takes_each_driver_once() {
    // Two sinks with fanout allowed: upstream breaks after the first match, so
    // the driver gets exactly one child.
    let mut ctx = common::make_context();
    let (lut, _) = wire_lut_ff(&mut ctx, 1);
    let (src, sink) = lutff_ports(&ctx);

    assert_eq!(constrain_cell_pairs(&mut ctx, &src, &sink, 1, true), 1);
    assert_eq!(ctx.design.clusters[&lut].constr_children.len(), 1);
    assert_eq!(
        constrain_cell_pairs(&mut ctx, &src, &sink, 1, true),
        0,
        "a second pass must not re-constrain an existing cluster"
    );
}

use eisenjoch::chipdb::{BelId, ChipDb};
use eisenjoch::common::PlaceStrength;
use eisenjoch::netlist::NetId;
use eisenjoch::netlist::Property;
use eisenjoch::packer::{pack_default, BindingFault};
use rstest::rstest;

fn fabulous_context() -> Context {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fabulous.bin");
    Context::new(ChipDb::load(&path).expect("FABulous chipdb loads"))
}

fn fabulous_lc_bels(ctx: &Context) -> [BelId; 2] {
    let chipdb = ctx.chipdb();
    let mut bels = chipdb
        .bels()
        .filter(|&bel| chipdb.bel_type(bel) == "FABULOUS_LC");
    [0, 1].map(|_| bels.next().expect("two FABULOUS_LC BELs"))
}

fn fabulous_non_lc_bel(ctx: &Context) -> BelId {
    let chipdb = ctx.chipdb();
    chipdb
        .bels()
        .find(|&bel| !matches!(chipdb.bel_type(bel), "FABULOUS_LC" | "GND_DRV" | "VCC_DRV"))
        .expect("a BEL that is not an LC or a constant driver")
}

fn bel_location(ctx: &Context, bel: BelId) -> String {
    let chipdb = ctx.chipdb();
    format!("{}.{}", chipdb.tile_name(bel.tile()), chipdb.bel_name(bel))
}

/// A `LUTFF_ESR` on net `d`, with E and R from cell `ctrl` so the stock
/// chipdb, which has no GND_DRV or VCC_DRV BEL, needs no constant tie.
fn add_flop(ctx: &mut Context, name: &str, d: NetId) -> CellId {
    let ff = common::add_cell(ctx, name, "LUTFF_ESR");
    common::sink(ctx, d, ff, "D");
    for (port, net) in [("E", "en"), ("R", "rst")] {
        let net = ctx.design.net_by_name(ctx.id(net)).expect("control net");
        common::sink(ctx, net, ff, port);
    }
    let q = common::add_net(ctx, &format!("{name}_q"));
    common::drive(ctx, q, ff, "O");
    ff
}

/// `lut.O -> d -> ff.D`, then `ff.O -> ff_q`.
fn lut_into_flop(ctx: &mut Context) -> (CellId, CellId) {
    let ctrl = common::add_cell(ctx, "ctrl", "CTRL");
    for (port, net) in [("EN", "en"), ("RST", "rst")] {
        let net = common::add_net(ctx, net);
        common::drive(ctx, net, ctrl, port);
    }
    let lut = common::add_cell(ctx, "lut", "LUT4");
    let init = ctx.id("INIT");
    ctx.design
        .cell_edit(lut)
        .set_param(init, Property::bit_vector("0110100110010110"));
    let d = common::add_net(ctx, "d");
    common::drive(ctx, d, lut, "O");
    let ff = add_flop(ctx, "ff", d);
    (lut, ff)
}

#[derive(Debug, Clone, Copy)]
enum BindingSource {
    Attribute,
    Context,
}

fn request_bel(ctx: &mut Context, cell: CellId, bel: BelId, source: BindingSource) {
    match source {
        BindingSource::Attribute => {
            let attr = ctx.id("BEL");
            let location = bel_location(ctx, bel);
            ctx.design
                .cell_edit(cell)
                .set_attr(attr, Property::string(location));
        }
        BindingSource::Context => assert!(ctx.bind_bel(bel, cell, PlaceStrength::User)),
    }
}

fn cell_named(ctx: &Context, name: &str) -> CellId {
    ctx.design
        .cell_by_name(ctx.id(name))
        .unwrap_or_else(|| panic!("cell {name} exists"))
}

fn registers(ctx: &Context, cell: CellId) -> bool {
    ctx.design.cell(cell).params.get(&ctx.id("FF")) == Some(&Property::bit_vector("1"))
}

fn illegal_binding(err: PackerError) -> (String, String, BindingFault) {
    match err {
        PackerError::IllegalBinding { cell, bel, fault } => (cell, bel, fault),
        other => panic!("expected IllegalBinding, got {other:?}"),
    }
}

#[rstest]
fn fabulous_bound_lut_packs_to_an_lc_on_its_bel(
    #[values(BindingSource::Attribute, BindingSource::Context)] source: BindingSource,
) {
    let mut ctx = fabulous_context();
    let (lut, _) = lut_into_flop(&mut ctx);
    let [bel, _] = fabulous_lc_bels(&ctx);
    request_bel(&mut ctx, lut, bel, source);
    pack_default(&mut ctx).expect("pack");
    let cell = ctx.design.cell(lut);
    assert_eq!(ctx.name_of(cell.cell_type), "FABULOUS_LC");
    assert_eq!(
        (cell.bel, cell.bel_strength),
        (Some(bel), PlaceStrength::User)
    );
    assert!(registers(&ctx, lut));
}

#[rstest]
#[case::lut_unbound_takes_the_flop_bel(BindingSource::Attribute, None, "lut", 0)]
#[case::lut_unbound_takes_the_flop_binding(BindingSource::Context, None, "lut", 0)]
#[case::lut_on_the_same_bel(BindingSource::Attribute, Some(0), "lut", 0)]
#[case::lut_on_another_bel_by_attribute(BindingSource::Attribute, Some(1), "ff$lc", 1)]
#[case::lut_on_another_bel_by_binding(BindingSource::Context, Some(1), "ff$lc", 1)]
fn fabulous_bound_flop_registers_the_lc_on_its_bel(
    #[case] source: BindingSource,
    #[case] lut_bel: Option<usize>,
    #[case] registered_lc: &str,
    #[case] lut_ends_on: usize,
) {
    let mut ctx = fabulous_context();
    let (lut, ff) = lut_into_flop(&mut ctx);
    let bels = fabulous_lc_bels(&ctx);
    request_bel(&mut ctx, ff, bels[0], source);
    if let Some(index) = lut_bel {
        request_bel(&mut ctx, lut, bels[index], source);
    }
    pack_default(&mut ctx).expect("pack");
    let lc = cell_named(&ctx, registered_lc);
    assert!(registers(&ctx, lc));
    assert_eq!(ctx.conflicting_bel_cell(bels[0]), Some(lc));
    assert_eq!(ctx.design.cell(lut).bel, Some(bels[lut_ends_on]));
}

#[rstest]
fn fabulous_lut_bound_to_a_non_lc_bel_is_a_type_mismatch(
    #[values(BindingSource::Attribute, BindingSource::Context)] source: BindingSource,
) {
    let mut ctx = fabulous_context();
    let (lut, _) = lut_into_flop(&mut ctx);
    let bel = fabulous_non_lc_bel(&ctx);
    request_bel(&mut ctx, lut, bel, source);
    let bel_type = ctx.chipdb().bel_type(bel).to_owned();
    let (cell, location, fault) = illegal_binding(pack_default(&mut ctx).unwrap_err());
    assert_eq!((cell.as_str(), location), ("lut", bel_location(&ctx, bel)));
    assert_eq!(
        fault,
        BindingFault::TypeMismatch {
            bel_type,
            packed_type: "FABULOUS_LC".into()
        }
    );
}

#[test]
fn fabulous_attribute_naming_another_bel_than_the_binding_is_rejected() {
    let mut ctx = fabulous_context();
    let (lut, _) = lut_into_flop(&mut ctx);
    let [bound, named] = fabulous_lc_bels(&ctx);
    request_bel(&mut ctx, lut, bound, BindingSource::Context);
    request_bel(&mut ctx, lut, named, BindingSource::Attribute);
    let (cell, location, fault) = illegal_binding(pack_default(&mut ctx).unwrap_err());
    assert_eq!(
        (cell.as_str(), location),
        ("lut", bel_location(&ctx, named))
    );
    assert_eq!(fault, BindingFault::AlreadyBound(bel_location(&ctx, bound)));
}

#[test]
fn fabulous_flop_and_fanout_lut_on_one_bel_are_rejected() {
    let mut ctx = fabulous_context();
    let (lut, ff) = lut_into_flop(&mut ctx);
    let d = ctx.design.net_by_name(ctx.id("d")).expect("net d");
    add_flop(&mut ctx, "other", d);
    let [bel, _] = fabulous_lc_bels(&ctx);
    request_bel(&mut ctx, lut, bel, BindingSource::Attribute);
    request_bel(&mut ctx, ff, bel, BindingSource::Attribute);
    let (cell, location, fault) = illegal_binding(pack_default(&mut ctx).unwrap_err());
    assert_eq!(
        (cell.as_str(), location),
        ("ff$lc", bel_location(&ctx, bel))
    );
    assert_eq!(fault, BindingFault::Occupied("lut".into()));
}

/// Follow `O` from `first` through each stage's one user and count the stages, each of which must register.
fn registered_stages(ctx: &Context, first: CellId) -> usize {
    let o = ctx.id("O");
    let mut stages = 0;
    let mut stage = Some(first);
    while let Some(cell) = stage {
        let name = ctx.name_of(ctx.design.cell(cell).name);
        assert!(registers(ctx, cell), "stage {name} registers");
        stages += 1;
        stage = ctx.design.cell(cell).port_net(o).and_then(|net| {
            let users: Vec<CellId> = ctx
                .design
                .net(net)
                .users()
                .iter()
                .filter(|user| user.is_connected())
                .map(|user| user.cell)
                .collect();
            match users[..] {
                [] => None,
                [next] => Some(next),
                _ => panic!("stage {name} drives more than one cell"),
            }
        });
    }
    stages
}

#[rstest]
#[case::two_flops(2)]
#[case::three_flops(3)]
fn fabulous_flop_chain_keeps_one_register_per_flop(#[case] flops: usize) {
    let mut ctx = fabulous_context();
    let (lut, mut last) = lut_into_flop(&mut ctx);
    let o = ctx.id("O");
    for stage in 1..flops {
        let q = ctx.design.cell(last).port_net(o).expect("flop output net");
        last = add_flop(&mut ctx, &format!("ff{stage}"), q);
    }
    pack_default(&mut ctx).expect("pack");
    assert_eq!(registered_stages(&ctx, lut), flops);
}

use eisenjoch::flow::{place, FlowOptions};
use eisenjoch::packer::PadFault;

const FABULOUS_IO: &str = "IO_1_bidirectional_frame_config_pass";

/// A `$nextpnr_IBUF` for top-level port `port` whose net reaches each `(cell, port)` peer.
fn top_input(ctx: &mut Context, port: &str, peers: &[(&str, &str)]) -> CellId {
    let buffer = common::add_cell(ctx, &format!("$io${port}"), "$nextpnr_IBUF");
    let net = common::add_net(ctx, port);
    common::drive(ctx, net, buffer, "O");
    for &(cell, pin) in peers {
        let peer = match ctx.design.cell_by_name(ctx.id(cell)) {
            Some(peer) => peer,
            None => common::add_cell(ctx, cell, FABULOUS_IO),
        };
        common::sink_as(ctx, net, peer, pin, PortType::InOut);
    }
    buffer
}

#[test]
fn fabulous_pad_buffers_leave_only_placeable_io_cells() {
    let mut ctx = fabulous_context();
    top_input(&mut ctx, "din", &[("din_pad", "PAD")]);
    let dout_pad = common::add_cell(&mut ctx, "dout_pad", FABULOUS_IO);
    let dout = common::add_net(&mut ctx, "dout");
    common::drive(&mut ctx, dout, dout_pad, "PAD");
    let obuf = common::add_cell(&mut ctx, "$io$dout", "$nextpnr_OBUF");
    common::sink(&mut ctx, dout, obuf, "I");

    pack_default(&mut ctx).expect("pack");
    let types: Vec<&str> = ctx
        .design
        .iter_alive_cells()
        .map(|(_, cell)| ctx.name_of(cell.cell_type))
        .collect();
    assert!(
        types
            .iter()
            .all(|t| !t.starts_with("$nextpnr_") && *t != "IOB"),
        "pseudo-buffers survive packing: {types:?}"
    );
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fabulous.bin");
    let mut options = FlowOptions::new(path, "unused.json");
    options.timing_driven = false;
    place(&mut ctx, &options).expect("both IO cells take IO BELs");
}

#[rstest]
#[case::no_peer(&[], PadFault::NoPad)]
#[case::not_a_pad(&[("pad", "O")], PadFault::NotPad("pad.O".into()))]
#[case::two_pads(
    &[("pad_a", "PAD"), ("pad_b", "PAD")],
    PadFault::TwoPads("pad_a.PAD".into(), "pad_b.PAD".into())
)]
fn fabulous_pad_buffer_without_one_pad_peer_is_rejected(
    #[case] peers: &[(&str, &str)],
    #[case] expected: PadFault,
) {
    let mut ctx = fabulous_context();
    top_input(&mut ctx, "din", peers);
    match pack_default(&mut ctx) {
        Err(PackerError::TopLevelPort { port, fault }) => {
            assert_eq!((port.as_str(), fault), ("din", expected));
        }
        other => panic!("expected a TopLevelPort error, got {other:?}"),
    }
}

use eisenjoch::chipdb::Loc;
use eisenjoch::packer::CarryFault;

const FULL_ADDER_SUM: &str = "1001011010010110";

/// `len` `LUT4_HA` cells `ha0..`, joined Co -> Ci from `ha0`, whose Ci is unconnected. A LUT1
/// `operand` feeds every I2, and the last Co drives a net with no user.
fn carry_chain(ctx: &mut Context, len: usize) -> Vec<CellId> {
    let source = common::add_cell(ctx, "operand", "LUT1");
    let init = ctx.id("INIT");
    ctx.design
        .cell_edit(source)
        .set_param(init, Property::bit_vector("10"));
    let operand = common::add_net(ctx, "operand_o");
    common::drive(ctx, operand, source, "O");
    let mut carry_in: Option<NetId> = None;
    (0..len)
        .map(|k| {
            let cell = common::add_cell(ctx, &format!("ha{k}"), "LUT4_HA");
            ctx.design
                .cell_edit(cell)
                .set_param(init, Property::bit_vector(FULL_ADDER_SUM));
            common::sink(ctx, operand, cell, "I2");
            if let Some(net) = carry_in {
                common::sink(ctx, net, cell, "Ci");
            }
            let carry_out = common::add_net(ctx, &format!("c{k}"));
            common::drive(ctx, carry_out, cell, "Co");
            carry_in = Some(carry_out);
            cell
        })
        .collect()
}

#[rstest]
#[case::selects_ci(Some("1"), "1")]
#[case::selects_ci_by_default(None, "1")]
#[case::reads_i0(Some("0"), "0")]
fn fabulous_carry_lut_becomes_an_lc_that_names_i0mux_by_its_belmap_key(
    #[case] i0mux: Option<&str>,
    #[case] feature: &str,
) {
    let mut ctx = fabulous_context();
    let [ha] = carry_chain(&mut ctx, 1)[..] else {
        unreachable!("one carry LUT")
    };
    if let Some(value) = i0mux {
        let key = ctx.id("I0MUX");
        ctx.design
            .cell_edit(ha)
            .set_param(key, Property::bit_vector(value));
    }
    pack_default(&mut ctx).expect("pack");
    let cell = ctx.design.cell(ha);
    let param = |name: &str| cell.params.get(&ctx.id(name)).cloned();
    assert_eq!(ctx.name_of(cell.cell_type), "FABULOUS_LC");
    assert_eq!(
        (param("INIT"), param("I0mux"), param("I0MUX")),
        (
            Some(Property::bit_vector(FULL_ADDER_SUM)),
            Some(Property::bit_vector(feature)),
            None
        )
    );
}

fn chain_locations(ctx: &Context, chain: &[CellId], head_bel: BelId) -> Vec<Loc> {
    let placement = ctx
        .cluster_placement(chain[0], head_bel)
        .expect("the chain fits below its head");
    chain
        .iter()
        .map(|cell| {
            let (_, bel) = placement
                .iter()
                .find(|(member, _)| member == cell)
                .expect("every chain member is in the cluster");
            ctx.chipdb().bel_loc(*bel)
        })
        .collect()
}

/// The stock LUT4AB tile chains LA..LH, then LH_Co reaches LA_Ci of the tile at y - 1.
fn lut4ab_chain(head: Loc, len: usize) -> Vec<Loc> {
    (0..len as i32)
        .map(|k| Loc::new(head.x, head.y - k / 8, k % 8))
        .collect()
}

#[rstest]
#[case::within_a_tile(2)]
#[case::into_the_next_tile(9)]
#[case::across_three_tiles(17)]
fn fabulous_carry_chain_follows_the_dedicated_co_to_ci_wiring(#[case] len: usize) {
    let mut ctx = fabulous_context();
    let chain = carry_chain(&mut ctx, len);
    pack_default(&mut ctx).expect("pack");
    let head = Loc::new(1, 14, 0);
    let head_bel = ctx.bel_by_location(head).expect("X1Y14 has LC A");
    assert_eq!(
        chain_locations(&ctx, &chain, head_bel),
        lut4ab_chain(head, len)
    );
}

#[test]
fn fabulous_carry_chain_places_as_one_macro() {
    let mut ctx = fabulous_context();
    let chain = carry_chain(&mut ctx, 17);
    pack_default(&mut ctx).expect("pack");
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fabulous.bin");
    let mut options = FlowOptions::new(path, "unused.json");
    options.timing_driven = false;
    place(&mut ctx, &options).expect("a column holds the chain");
    let placed: Vec<Loc> = chain
        .iter()
        .map(|&cell| {
            let bel = ctx.design.cell(cell).bel.expect("chain member placed");
            ctx.chipdb().bel_loc(bel)
        })
        .collect();
    assert_eq!(placed, lut4ab_chain(placed[0], chain.len()));
}

#[test]
fn fabulous_carry_lut_keeps_its_chain_when_a_flop_merges_into_it() {
    let mut ctx = fabulous_context();
    let ctrl = common::add_cell(&mut ctx, "ctrl", "CTRL");
    for (port, net) in [("EN", "en"), ("RST", "rst")] {
        let net = common::add_net(&mut ctx, net);
        common::drive(&mut ctx, net, ctrl, port);
    }
    let chain = carry_chain(&mut ctx, 2);
    let sum = common::add_net(&mut ctx, "sum");
    common::drive(&mut ctx, sum, chain[1], "O");
    add_flop(&mut ctx, "ff", sum);
    pack_default(&mut ctx).expect("pack");
    assert!(registers(&ctx, chain[1]));
    assert_eq!(ctx.design.cell(chain[1]).cluster, Some(chain[0]));
}

#[derive(Debug, Clone, Copy)]
enum Miswire {
    CoIntoLut,
    CiFromLut,
    PinnedMember,
}

fn miswire(ctx: &mut Context, chain: &[CellId], miswire: Miswire) {
    let lut = common::add_cell(ctx, "lut", "LUT1");
    let init = ctx.id("INIT");
    ctx.design
        .cell_edit(lut)
        .set_param(init, Property::bit_vector("10"));
    match miswire {
        Miswire::CoIntoLut => {
            let co = ctx.id("Co");
            let carry_out = ctx.design.cell(chain[1]).port_net(co).expect("Co net");
            common::sink(ctx, carry_out, lut, "I0");
        }
        Miswire::CiFromLut => {
            let net = common::add_net(ctx, "lut_o");
            common::drive(ctx, net, lut, "O");
            common::sink(ctx, net, chain[0], "Ci");
        }
        Miswire::PinnedMember => {
            let bel = ctx
                .bel_by_location(Loc::new(1, 14, 1))
                .expect("X1Y14 has LC B");
            request_bel(ctx, chain[1], bel, BindingSource::Attribute);
        }
    }
}

#[rstest]
#[case::co_into_a_lut(Miswire::CoIntoLut, "ha1", CarryFault::CoLeavesChain("lut.I0".into()))]
#[case::ci_from_a_lut(Miswire::CiFromLut, "ha0", CarryFault::CiNotFromCarry("lut.O".into()))]
#[case::pinned_member(Miswire::PinnedMember, "ha1", CarryFault::Pinned("X1Y14.B".into()))]
fn fabulous_carry_chain_the_dedicated_wiring_cannot_carry_is_rejected(
    #[case] wiring: Miswire,
    #[case] cell: &str,
    #[case] expected: CarryFault,
) {
    let mut ctx = fabulous_context();
    let chain = carry_chain(&mut ctx, 2);
    miswire(&mut ctx, &chain, wiring);
    match pack_default(&mut ctx) {
        Err(PackerError::CarryChain { cell: got, fault }) => {
            assert_eq!((got.as_str(), fault), (cell, expected));
        }
        other => panic!("expected a CarryChain error, got {other:?}"),
    }
}

const PREMAPPED_LC: &str = "LUT4c_frame_config_dffesr";

/// A fabmap-style `lc` with BelMap parameters `params` and port `port` tied to GND.
fn premapped_lc_tied(ctx: &mut Context, params: &[(&str, &str)], port: &str) -> CellId {
    let lc = common::add_cell(ctx, "lc", PREMAPPED_LC);
    for &(key, value) in params {
        let key = ctx.id(key);
        ctx.design
            .cell_edit(lc)
            .set_param(key, Property::bit_vector(value));
    }
    let o = common::add_net(ctx, "lc_o");
    common::drive(ctx, o, lc, "O");
    let gnd = common::add_net(ctx, "$PACKER_GND_NET");
    common::sink(ctx, gnd, lc, port);
    lc
}

#[rstest]
#[case::clock_of_an_unregistered_lc(&[("FF", "0")], "UserCLK", "CLK", false)]
#[case::carry_in_nothing_reads(&[("I0mux", "0")], "Ci", "Ci", false)]
#[case::input_0_under_i0mux(&[("I0mux", "1")], "I[0]", "I0", false)]
#[case::lut_input(&[("FF", "0")], "I[1]", "I1", true)]
fn fabulous_premapped_lc_keeps_a_constant_tie_only_on_a_pin_it_reads(
    #[case] params: &[(&str, &str)],
    #[case] port: &str,
    #[case] pin: &str,
    #[case] kept: bool,
) {
    let mut ctx = fabulous_context();
    let lc = premapped_lc_tied(&mut ctx, params, port);
    pack_default(&mut ctx).expect("pack");
    let cell = ctx.design.cell(lc);
    assert_eq!(ctx.name_of(cell.cell_type), "FABULOUS_LC");
    assert_eq!(cell.port_net(ctx.id(pin)).is_some(), kept);
    assert!(cell.port_net(ctx.id(port)).is_none() || port == pin);
}

#[test]
fn fabulous_premapped_lc_with_a_configuration_port_is_rejected() {
    let mut ctx = fabulous_context();
    premapped_lc_tied(&mut ctx, &[("FF", "0")], "ConfigBits[0]");
    match pack_default(&mut ctx) {
        Err(PackerError::Generic(message)) => {
            assert!(message.contains("port ConfigBits[0]"), "{message}");
        }
        other => panic!("expected a Generic error, got {other:?}"),
    }
}

#[test]
fn fabulous_premapped_lc_with_ff_cleared_absorbs_the_flop_it_alone_drives() {
    let mut ctx = fabulous_context();
    let ctrl = common::add_cell(&mut ctx, "ctrl", "CTRL");
    for (port, net) in [("EN", "en"), ("RST", "rst")] {
        let net = common::add_net(&mut ctx, net);
        common::drive(&mut ctx, net, ctrl, port);
    }
    let lc = premapped_lc_tied(&mut ctx, &[("FF", "0")], "I[1]");
    let o = ctx
        .design
        .net_by_name(ctx.id("lc_o"))
        .expect("LC output net");
    add_flop(&mut ctx, "ff", o);
    pack_default(&mut ctx).expect("pack");
    assert!(registers(&ctx, lc));
    assert!(ctx.design.cell_by_name(ctx.id("ff$lc")).is_none());
}
