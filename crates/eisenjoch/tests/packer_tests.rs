mod common;

use eisenjoch::chipdb::{BelId, Loc};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::flow::{place, FlowOptions};
use eisenjoch::netlist::{CellId, CellPin, NetId, PortType, Property};
use eisenjoch::packer::helpers::{connect_port, disconnect_port};
use eisenjoch::packer::passes::{
    constrain_cell_pairs, pack_constants, pack_io, remove_nextpnr_iobs,
};
use eisenjoch::packer::rules::{get_packing_rules, CellTypePort};
use eisenjoch::packer::tagger::CellTagger;
use eisenjoch::packer::{
    pack, pack_default, BindingFault, CarryFault, PackerError, PadFault, GND_NET, VCC_NET,
};
use eisenjoch::plugin::{PackerPlugin, PluginContext, PluginError};
use rstest::rstest;

#[rstest]
#[case::generic(
    PackerError::Generic("something broke".into()),
    "Packer error: something broke"
)]
#[case::unsupported_cell_type(
    PackerError::UnsupportedCellType("WEIRD_CELL".into()),
    "Unsupported cell type: WEIRD_CELL"
)]
fn packer_error_names_its_fault(#[case] error: PackerError, #[case] expected: &str) {
    assert_eq!(error.to_string(), expected);
}

#[rstest]
#[case::minimal(common::make_context())]
#[case::example(common::make_example_context())]
fn an_empty_design_packs(#[case] mut ctx: Context) {
    pack_default(&mut ctx).expect("pack");
}

#[rstest]
#[case::output_drives("O", PortType::Out, true)]
#[case::input_joins_the_users("D", PortType::In, false)]
fn a_connected_port_takes_its_direction_until_it_is_disconnected(
    #[case] port: &str,
    #[case] port_type: PortType,
    #[case] drives: bool,
) {
    let mut ctx = common::make_context();
    let cell = common::add_cell(&mut ctx, "cell", "LUT6");
    let net = common::add_net(&mut ctx, "net");
    let port = ctx.id(port);
    ctx.design.cell_edit(cell).add_port(port, port_type);
    connect_port(&mut ctx, cell, port, net);
    let pin = CellPin::new(cell, port);
    assert_eq!(ctx.design.cell(cell).port_net(port), Some(net));
    assert_eq!(ctx.net(net).driver(), drives.then_some(pin));
    assert_eq!(
        ctx.net(net).connected_users().any(|user| user == pin),
        !drives
    );

    disconnect_port(&mut ctx, cell, port);
    assert_eq!(ctx.design.cell(cell).port_net(port), None);
    assert_eq!(ctx.net(net).driver(), None);
    assert_eq!(ctx.net(net).fanout(), 0);
}

#[test]
fn a_missing_port_disconnects_and_renames_as_a_no_op() {
    let mut ctx = common::make_context();
    let cell = common::add_cell(&mut ctx, "cell", "LUT6");
    let (missing, renamed) = (ctx.id("NONEXISTENT"), ctx.id("Q"));
    disconnect_port(&mut ctx, cell, missing);
    ctx.design.cell_edit(cell).rename_port(missing, renamed);
    assert_eq!(ctx.design.cell(cell).num_ports(), 0);
}

#[test]
fn a_renamed_port_keeps_its_net() {
    let mut ctx = common::make_context();
    let cell = common::add_cell(&mut ctx, "cell", "LUT6");
    let net = common::add_net(&mut ctx, "net");
    common::drive(&mut ctx, net, cell, "O");
    let (old, new) = (ctx.id("O"), ctx.id("Q"));
    ctx.design.cell_edit(cell).rename_port(old, new);
    let cell = ctx.design.cell(cell);
    assert!(cell.port_data(old).is_none());
    assert_eq!(cell.port_net(new), Some(net));
}

#[rstest]
#[case::once(1)]
#[case::twice(2)]
fn pack_constants_drives_both_constant_nets(#[case] passes: usize) {
    let mut ctx = common::make_context();
    for _ in 0..passes {
        pack_constants(&mut ctx);
    }
    for (cell, net) in [("$PACKER_GND", GND_NET), ("$PACKER_VCC", VCC_NET)] {
        let net = ctx.design.net_by_name(ctx.id(net)).expect("constant net");
        let driver = ctx.net(net).driver().expect("the constant net is driven");
        assert_eq!(driver.cell, cell_named(&ctx, cell));
    }
}

#[rstest]
#[case::input("$nextpnr_IBUF", "IOB")]
#[case::output("$nextpnr_OBUF", "IOB")]
#[case::bidirectional("$nextpnr_IOBUF", "IOB")]
#[case::not_a_buffer("LUT6", "LUT6")]
fn pack_io_retypes_only_the_pseudo_buffers(#[case] cell_type: &str, #[case] expected: &str) {
    let mut ctx = common::make_context();
    let cell = common::add_cell(&mut ctx, "cell", cell_type);
    pack_io(&mut ctx);
    assert_eq!(ctx.cell(cell).cell_type(), expected);
}

#[test]
fn removing_a_cell_hides_its_name_and_a_missing_name_is_a_no_op() {
    let mut ctx = common::make_context();
    let name = ctx.id("doomed");
    common::add_cell(&mut ctx, "doomed", "LUT6");
    assert!(ctx.design.cell_by_name(name).is_some());
    for _ in 0..2 {
        ctx.design.remove_cell(name);
        assert!(ctx.design.cell_by_name(name).is_none());
    }
}

/// The minimal chipdb has one LUT6 BEL per tile and no DFF BEL.
#[rstest]
#[case::no_tile_limits_a_type_without_a_bel("DFF", true)]
#[case::the_tile_has_no_second_lut("LUT6", false)]
fn a_lut_packs_with_a_cell_its_tile_has_room_for(#[case] other: &str, #[case] expected: bool) {
    let mut ctx = common::make_context();
    let lut = common::add_cell(&mut ctx, "lut", "LUT6");
    let other = common::add_cell(&mut ctx, "other", other);
    assert_eq!(CellTagger::new(&ctx).may_pack(&ctx, lut, other), expected);
}

#[test]
fn a_packing_rule_clusters_its_driver_and_user() {
    let mut ctx = common::make_example_context();
    ctx.populate_bel_buckets();
    let rules = get_packing_rules(&ctx);
    let rule = rules.first().expect("the example chipdb gives rules");
    let (driver_port, user_port) = (rule.driver.port, rule.user.port);
    let driver = ctx.design.add_cell(ctx.id("driver"), rule.driver.cell_type);
    let user = ctx.design.add_cell(ctx.id("user"), rule.user.cell_type);
    let net = common::add_net(&mut ctx, "net");
    ctx.design
        .cell_edit(driver)
        .add_port(driver_port, PortType::Out);
    ctx.design.cell_edit(user).add_port(user_port, PortType::In);
    connect_port(&mut ctx, driver, driver_port, net);
    connect_port(&mut ctx, user, user_port, net);

    pack_default(&mut ctx).expect("pack");
    let (driver, user) = (ctx.design.cell(driver), ctx.design.cell(user));
    assert!(driver.cluster.is_some(), "the driver is in a cluster");
    assert_eq!(driver.cluster, user.cluster);
    assert_eq!(driver.constr_z, rule.base_z);
    assert_eq!(user.constr_z, rule.rel_z);
}

#[test]
fn constraints_are_zero_until_set() {
    let mut ctx = common::make_context();
    let cell = common::add_cell(&mut ctx, "cell", "LUT6");
    let constraints = |ctx: &Context| {
        let cell = ctx.design.cell(cell);
        (
            cell.constr_x,
            cell.constr_y,
            cell.constr_z,
            cell.constr_abs_z,
        )
    };
    assert_eq!(constraints(&ctx), (0, 0, 0, false));
    ctx.design.cell_edit(cell).set_constraints(1, 2, 3, true);
    assert_eq!(constraints(&ctx), (1, 2, 3, true));
}

#[rstest]
#[case::present("LUT6", &[0], 1)]
#[case::absent("NONEXISTENT", &[], 0)]
fn the_minimal_chipdb_counts_bels_of_a_type(
    #[case] bel_type: &str,
    #[case] tile_types: &[i32],
    #[case] count: usize,
) {
    let ctx = common::make_context();
    let chipdb = ctx.chipdb();
    assert_eq!(
        chipdb.compatible_tile_types_for_bel_type(bel_type),
        tile_types
    );
    assert_eq!(chipdb.bel_count_in_tile_type(0, bel_type), count);
}

#[rstest]
#[case::minimal(common::make_context(), false)]
#[case::example(common::make_example_context(), true)]
fn a_wire_is_shared_when_several_bel_pins_join_it(#[case] ctx: Context, #[case] shared: bool) {
    let chipdb = ctx.chipdb();
    let any_shared = (0..chipdb.num_tile_types() as i32)
        .any(|tile_type| !chipdb.shared_wires_in_tile_type(tile_type).is_empty());
    assert_eq!(any_shared, shared);
}

#[test]
fn the_example_chipdb_has_a_tile_type_with_luts() {
    let ctx = common::make_example_context();
    let tile_types = ctx.chipdb().compatible_tile_types_for_bel_type("LUT6");
    assert!(!tile_types.is_empty());
}

struct PseudoBuffer {
    pseudo: CellId,
    real: CellId,
    net: NetId,
}

/// One net joins the pseudo-cell and a real buffer, driven by the pseudo-cell when `pseudo_drives`.
fn wire_pseudo_buffer(
    ctx: &mut Context,
    cell_type: &str,
    port: &str,
    pseudo_drives: bool,
) -> PseudoBuffer {
    let net = common::add_net(ctx, "pad_net");
    let pseudo = common::add_cell(ctx, "$io$pad", cell_type);
    let real = common::add_cell(ctx, "real_buf", "INBUF");
    if pseudo_drives {
        common::drive(ctx, net, pseudo, port);
        common::sink(ctx, net, real, "PAD");
    } else {
        common::drive(ctx, net, real, "PAD");
        common::sink(ctx, net, pseudo, port);
    }
    PseudoBuffer { pseudo, real, net }
}

#[rstest]
#[case::input("$nextpnr_IBUF", "O", true)]
#[case::output("$nextpnr_OBUF", "I", false)]
#[case::bidirectional("$nextpnr_IOBUF", "IO", false)]
fn remove_nextpnr_iobs_trims_a_pseudo_buffer_once(
    #[case] cell_type: &str,
    #[case] port: &str,
    #[case] pseudo_drives: bool,
) {
    let mut ctx = common::make_context();
    let PseudoBuffer { pseudo, real, net } =
        wire_pseudo_buffer(&mut ctx, cell_type, port, pseudo_drives);

    assert_eq!(remove_nextpnr_iobs(&mut ctx), 1);
    assert!(!ctx.design.cell(pseudo).alive);
    assert!(ctx.design.cell(real).alive);
    let real_drives = (!pseudo_drives).then_some(real);
    assert_eq!(ctx.net(net).driver().map(|pin| pin.cell), real_drives);
    let users: Vec<CellPin> = ctx.net(net).users().to_vec();
    let expected = match pseudo_drives {
        true => CellPin::new(real, ctx.id("PAD")),
        false => CellPin::INVALID,
    };
    assert_eq!(users, [expected]);
    assert_eq!(remove_nextpnr_iobs(&mut ctx), 0);
}

#[test]
fn remove_nextpnr_iobs_leaves_real_cells_alone() {
    let mut ctx = common::make_context();
    let lut = common::add_cell(&mut ctx, "lut0", "LUT4");
    assert_eq!(remove_nextpnr_iobs(&mut ctx), 0);
    assert!(ctx.design.cell(lut).alive);
}

/// Build `LUT4.F -> net -> DFF.D`, with `extra_sinks` further DFFs on the net.
/// Returns (lut, first dff).
fn wire_lut_ff(ctx: &mut Context, extra_sinks: usize) -> (CellId, CellId) {
    let net = common::add_net(ctx, "lut_out");
    let lut = common::add_cell(ctx, "lut", "LUT4");
    common::drive(ctx, net, lut, "F");
    let flops: Vec<CellId> = (0..=extra_sinks)
        .map(|i| {
            let ff = common::add_cell(ctx, &format!("ff{i}"), "DFF");
            common::sink(ctx, net, ff, "D");
            ff
        })
        .collect();
    (lut, flops[0])
}

fn pair_luts_with_flops(ctx: &mut Context, allow_fanout: bool) -> usize {
    let source = [CellTypePort::new(ctx.id("LUT4"), ctx.id("F"))];
    let sink = [CellTypePort::new(ctx.id("DFF"), ctx.id("D"))];
    constrain_cell_pairs(ctx, &source, &sink, 1, allow_fanout)
}

#[rstest]
#[case::one_sink(0, false)]
#[case::fanout_allowed(1, true)]
fn constrain_cell_pairs_clusters_each_driver_once(
    #[case] extra_sinks: usize,
    #[case] allow_fanout: bool,
) {
    let mut ctx = common::make_context();
    let (lut, ff) = wire_lut_ff(&mut ctx, extra_sinks);
    assert_eq!(pair_luts_with_flops(&mut ctx, allow_fanout), 1);

    let child = ctx.design.cell(ff);
    assert_eq!(ctx.design.cell(lut).cluster, Some(lut));
    assert_eq!(child.cluster, Some(lut));
    assert_eq!((child.constr_z, child.constr_abs_z), (1, false));
    assert_eq!(ctx.design.clusters[&lut].constr_children, [ff]);
    assert_eq!(pair_luts_with_flops(&mut ctx, allow_fanout), 0);
}

#[rstest]
#[case::fanout_refused(1, false)]
#[case::sink_already_clustered(0, true)]
fn constrain_cell_pairs_leaves_the_driver_free(
    #[case] extra_sinks: usize,
    #[case] precluster_ff: bool,
) {
    let mut ctx = common::make_context();
    let (lut, ff) = wire_lut_ff(&mut ctx, extra_sinks);
    if precluster_ff {
        ctx.design.cell_edit(ff).set_cluster(Some(ff));
    }
    assert_eq!(pair_luts_with_flops(&mut ctx, false), 0);
    assert_eq!(ctx.design.cell(lut).cluster, None);
}

fn fabulous_context() -> Context {
    common::fixture_context("fabulous.bin")
}

fn place_untimed(ctx: &mut Context) {
    let mut options = FlowOptions::new(common::fixture("fabulous.bin"), "unused.json");
    options.timing_driven = false;
    place(ctx, &options).expect("the packed design places");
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

/// A `CTRL` cell that drives nets `en` and `rst`.
fn add_control_nets(ctx: &mut Context) {
    let ctrl = common::add_cell(ctx, "ctrl", "CTRL");
    for (port, net) in [("EN", "en"), ("RST", "rst")] {
        let net = common::add_net(ctx, net);
        common::drive(ctx, net, ctrl, port);
    }
}

fn set_param(ctx: &mut Context, cell: CellId, key: &str, bits: &str) {
    let key = ctx.id(key);
    ctx.design
        .cell_edit(cell)
        .set_param(key, Property::bit_vector(bits));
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
    add_control_nets(ctx);
    let lut = common::add_cell(ctx, "lut", "LUT4");
    set_param(ctx, lut, "INIT", "0110100110010110");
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
        let name = ctx.cell(cell).name();
        assert!(registers(ctx, cell), "stage {name} registers");
        stages += 1;
        stage = ctx.design.cell(cell).port_net(o).and_then(|net| {
            let users: Vec<CellId> = ctx
                .net(net)
                .connected_users()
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
    place_untimed(&mut ctx);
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

const FULL_ADDER_SUM: &str = "1001011010010110";

/// `len` `LUT4_HA` cells `ha0..`, joined Co -> Ci from `ha0`, whose Ci is unconnected. A LUT1
/// `operand` feeds every I2, and the last Co drives a net with no user.
fn carry_chain(ctx: &mut Context, len: usize) -> Vec<CellId> {
    let source = common::add_cell(ctx, "operand", "LUT1");
    set_param(ctx, source, "INIT", "10");
    let operand = common::add_net(ctx, "operand_o");
    common::drive(ctx, operand, source, "O");
    let mut carry_in: Option<NetId> = None;
    (0..len)
        .map(|k| {
            let cell = common::add_cell(ctx, &format!("ha{k}"), "LUT4_HA");
            set_param(ctx, cell, "INIT", FULL_ADDER_SUM);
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
        set_param(&mut ctx, ha, "I0MUX", value);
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
    place_untimed(&mut ctx);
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
    add_control_nets(&mut ctx);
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
    set_param(ctx, lut, "INIT", "10");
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
        set_param(ctx, lc, key, value);
    }
    let o = common::add_net(ctx, "lc_o");
    common::drive(ctx, o, lc, "O");
    let gnd = common::add_net(ctx, GND_NET);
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
    add_control_nets(&mut ctx);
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

/// Names the top module, or fails when it has no name to give.
struct NamingPacker(Option<&'static str>);

impl PackerPlugin for NamingPacker {
    fn pack(&mut self, ctx: &mut PluginContext) -> Result<(), PluginError> {
        let name = self
            .0
            .ok_or_else(|| PluginError::Generic("no name".to_owned()))?;
        let name = ctx.id(name);
        ctx.design_mut().top_module = name;
        Ok(())
    }
}

#[test]
fn a_plugin_packs_in_place_of_the_built_in_packer() {
    let mut ctx = common::make_context();
    pack(&mut ctx, Some(&mut NamingPacker(Some("packed")))).expect("the plugin packs");
    assert_eq!(ctx.design.top_module, ctx.id("packed"));
    assert_eq!(ctx.design.num_cells(), 0);
}

#[test]
fn the_error_of_a_plugin_reaches_the_caller() {
    let mut ctx = common::make_context();
    let error = pack(&mut ctx, Some(&mut NamingPacker(None))).expect_err("the plugin fails");
    assert!(matches!(error, PackerError::Plugin(_)), "{error}");
}

#[test]
fn the_built_in_packer_runs_without_a_plugin() {
    let mut ctx = common::make_context();
    pack(&mut ctx, None).expect("the built-in packer packs");
    assert_ne!(ctx.design.num_cells(), 0);
}
