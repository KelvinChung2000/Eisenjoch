mod common;

use eisenjoch::chipdb::Loc;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::{fixup_lut_pairs, Context};
use eisenjoch::netlist::{CellId, NetId, Property};
use eisenjoch::packer::{pack_default, ClusterFault, PackerError};
use rstest::rstest;

const LETTERS: usize = 4;

#[derive(Clone, Copy)]
enum SelectSource {
    /// A LUT for each S pin.
    OwnLut,
    /// One LUT for every S pin.
    SharedLut,
    FlipFlop,
}

fn lut(ctx: &mut Context, name: &str) -> NetId {
    let cell = common::add_cell(ctx, name, "SLICE_LUTX");
    let init = ctx.id("INIT");
    ctx.design
        .cell_edit(cell)
        .set_param(init, Property::BitVector("10".to_owned()));
    let net = common::add_net(ctx, &format!("{name}_o"));
    common::drive(ctx, net, cell, "O6");
    let source = common::add_cell(ctx, &format!("{name}_source"), "SLICE_FFX");
    let input = common::add_net(ctx, &format!("{name}_i"));
    common::drive(ctx, input, source, "Q");
    common::sink(ctx, input, cell, "A1");
    net
}

fn flip_flop(ctx: &mut Context, name: &str) -> NetId {
    let cell = common::add_cell(ctx, name, "SLICE_FFX");
    let net = common::add_net(ctx, &format!("{name}_q"));
    common::drive(ctx, net, cell, "Q");
    net
}

/// A chain of `slices` `CARRY4` cells, the first one at the bottom.
fn carry_chain(ctx: &mut Context, slices: usize, source: SelectSource) -> Vec<CellId> {
    let shared = match source {
        SelectSource::OwnLut => None,
        SelectSource::SharedLut => Some(lut(ctx, "shared")),
        SelectSource::FlipFlop => Some(flip_flop(ctx, "shared")),
    };
    let chain: Vec<CellId> = (0..slices)
        .map(|i| common::add_cell(ctx, &format!("carry{i}"), "CARRY4"))
        .collect();
    for (slice, &carry) in chain.iter().enumerate() {
        for letter in 0..LETTERS {
            let select = shared.unwrap_or_else(|| lut(ctx, &format!("select{slice}_{letter}")));
            common::sink(ctx, select, carry, &format!("S{letter}"));
        }
    }
    for (i, pair) in chain.windows(2).enumerate() {
        let net = common::add_net(ctx, &format!("cascade{i}"));
        common::drive(ctx, net, pair[0], "CO3");
        common::sink(ctx, net, pair[1], "CIN");
    }
    chain
}

fn loc_from(ctx: &Context, root: CellId, cell: CellId) -> Loc {
    let info = ctx.design.cell(cell);
    assert_eq!(info.cluster, Some(root), "{}", ctx.cell(cell).name());
    match cell == root {
        true => Loc::new(0, 0, 0),
        false => Loc::new(info.constr_x, info.constr_y, info.constr_z),
    }
}

/// Bind the cluster of `root` where it first fits and check every member with the site rules.
fn bind_where_it_is_valid(ctx: &mut Context, root: CellId) {
    let bels = ctx.bucket_bel_list(ctx.design.cell(root).cell_type);
    let mut placements = bels.iter().map(|&bel| ctx.cluster_placement(root, bel));
    let placement = placements.find_map(|placement| placement);
    let placement = placement.expect("the cluster fits the device");
    for &(cell, bel) in &placement {
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Strong));
    }
    for (cell, bel) in placement {
        assert!(ctx.is_bel_location_valid(bel), "{}", ctx.cell(cell).name());
    }
}

#[rstest]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_carry_chain_packs_into_one_legal_column(
    #[values(1, 2, 12)] slices: usize,
    #[values(SelectSource::OwnLut, SelectSource::SharedLut, SelectSource::FlipFlop)]
    source: SelectSource,
) {
    let mut ctx = common::xc7a50t();
    let chain = carry_chain(&mut ctx, slices, source);
    common::pack_over_links(&mut ctx).expect("pack");
    let root = ctx
        .design
        .cell(chain[0])
        .cluster
        .expect("the chain is clustered");
    let base = loc_from(&ctx, root, chain[0]);
    for (above, &carry) in chain.iter().enumerate() {
        let at = loc_from(&ctx, root, carry);
        assert_eq!(at, Loc::new(base.x, base.y - above as i32, base.z));
        for letter in 0..LETTERS {
            let port = ctx.id(&format!("S{letter}"));
            let select = ctx
                .design
                .cell(carry)
                .port_net(port)
                .expect("S is connected");
            let driver = ctx.net(select).driver().expect("S is driven").cell;
            assert_eq!(ctx.cell(driver).cell_type(), "SLICE_LUTX");
            let slot = Loc::new(at.x, at.y, at.z - 15 + 16 * letter as i32);
            assert_eq!(loc_from(&ctx, root, driver), slot);
        }
    }
    bind_where_it_is_valid(&mut ctx, root);
}

#[derive(Clone, Copy)]
enum CarryFrom {
    Itself,
    /// `O ^ S` of this slice and letter.
    Letter(usize, usize),
    /// `O[0]` of a slice that extends the chain.
    Extension,
}

#[rstest]
#[case::the_letter_above(1, 0, true, CarryFrom::Letter(0, 1))]
#[case::the_slice_above(2, 3, true, CarryFrom::Letter(1, 0))]
#[case::above_the_top(1, 3, true, CarryFrom::Extension)]
#[case::the_sum_is_unused(1, 0, false, CarryFrom::Itself)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_carry_that_competes_with_its_sum_leaves_elsewhere(
    #[case] slices: usize,
    #[case] letter: usize,
    #[case] sum_is_used: bool,
    #[case] from: CarryFrom,
) {
    let mut ctx = common::xc7a50t();
    let chain = carry_chain(&mut ctx, slices, SelectSource::OwnLut);
    let carry = ctx.id(&format!("CO{letter}"));
    let carry = ctx
        .design
        .cell(chain[0])
        .port_net(carry)
        .unwrap_or_else(|| {
            let net = common::add_net(&mut ctx, "carry");
            common::drive(&mut ctx, net, chain[0], &format!("CO{letter}"));
            net
        });
    let user = common::add_cell(&mut ctx, "user", "SLICE_LUTX");
    common::sink(&mut ctx, carry, user, "A1");
    if sum_is_used {
        let sum = common::add_net(&mut ctx, "sum");
        common::drive(&mut ctx, sum, chain[0], &format!("O{letter}"));
        common::sink(&mut ctx, sum, user, "A2");
    }
    common::pack_over_links(&mut ctx).expect("pack");
    let net_on = |cell: CellId, port: &str| ctx.design.cell(cell).port_net(ctx.id(port));
    let read = net_on(user, "A1").expect("the user reads the carry");
    let driver = ctx.net(read).driver().expect("the carry is driven");
    match from {
        CarryFrom::Itself => assert_eq!(read, carry),
        CarryFrom::Letter(slice, letter) => {
            let init = ctx.design.cell(driver.cell).params.get(&ctx.id("INIT"));
            assert_eq!(init, Some(&Property::BitVector("0110".to_owned())));
            let [sum, select] =
                ["O", "S"].map(|pin| net_on(chain[slice], &format!("{pin}{letter}")));
            assert_eq!(net_on(driver.cell, "A1"), sum);
            assert!(net_on(driver.cell, "A2").is_some() && select.is_some());
        }
        CarryFrom::Extension => {
            assert_eq!(ctx.cell(driver.cell).cell_type(), "CARRY4");
            assert_eq!(ctx.name_of(driver.port), "O0");
            assert_eq!(net_on(driver.cell, "CIN"), Some(carry));
        }
    }
    let root = ctx
        .design
        .cell(chain[0])
        .cluster
        .expect("the chain is clustered");
    bind_where_it_is_valid(&mut ctx, root);
}

#[test]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_carry_out_into_two_chains_is_rejected() {
    let mut ctx = common::xc7a50t();
    let chain = carry_chain(&mut ctx, 2, SelectSource::OwnLut);
    let cascade = ctx.design.cell(chain[1]).port_net(ctx.id("CIN"));
    let other = common::add_cell(&mut ctx, "other", "CARRY4");
    common::sink(&mut ctx, cascade.expect("CIN is connected"), other, "CIN");
    let error = common::pack_over_links(&mut ctx).expect_err("one CO3 wire reaches one CIN");
    assert!(
        matches!(&error, PackerError::Generic(text) if text.contains("carry0.CO3 drives both")),
        "{error}"
    );
}

/// `CO3` reaches the slice above over `COUT` and all other users over `DMUX`, which `O5` of the
/// LUT beside it needs too.
#[rstest]
#[case::cascade(true, false, true)]
#[case::routed(false, true, false)]
#[case::both(true, true, false)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_carry_out_needs_the_output_mux_for_a_routed_user(
    #[case] cascades: bool,
    #[case] is_routed: bool,
    #[case] legal: bool,
) {
    let mut ctx = common::xc7a50t();
    let carry = common::add_cell(&mut ctx, "carry", "CARRY4");
    let carry_out = common::add_net(&mut ctx, "carry_out");
    common::drive(&mut ctx, carry_out, carry, "CO3");
    let low = common::add_net(&mut ctx, "low");
    let lut = common::add_cell(&mut ctx, "lut", "SLICE_LUTX");
    common::drive(&mut ctx, low, lut, "O5");
    let user = common::add_cell(&mut ctx, "user", "SLICE_LUTX");
    common::sink(&mut ctx, low, user, "A1");
    if is_routed {
        common::sink(&mut ctx, carry_out, user, "A2");
    }
    if cascades {
        let above = common::add_cell(&mut ctx, "above", "CARRY4");
        common::sink(&mut ctx, carry_out, above, "CIN");
    }
    let slot = |ctx: &Context, bel: &str| {
        let name = format!("X13Y10/SLICE_X0Y0.{bel}");
        ctx.chipdb()
            .bel_by_name(&name)
            .expect("the slice has the BEL")
    };
    let (carry_bel, lut_bel) = (slot(&ctx, "CARRY4"), slot(&ctx, "D5LUT"));
    assert!(ctx.bind_bel(carry_bel, carry, PlaceStrength::Fixed));
    assert!(ctx.bind_bel(lut_bel, lut, PlaceStrength::Fixed));
    assert_eq!(ctx.is_bel_location_valid(carry_bel), legal);
}

/// The X input of letter A brings a routed net to `CYINIT` or to `DI0`, not one net to each.
#[rstest]
#[case::cyinit_alone(&["CYINIT"], &[], true)]
#[case::one_net_on_both(&["CYINIT", "DI0"], &[], true)]
#[case::a_net_on_each(&["CYINIT"], &["DI0"], false)]
#[case::the_other_net_on_di1(&["CYINIT"], &["DI1"], true)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn cyinit_and_di0_share_one_input(
    #[case] first_pins: &[&str],
    #[case] second_pins: &[&str],
    #[case] is_legal: bool,
) {
    let mut ctx = common::xc7a50t();
    let carry = common::add_cell(&mut ctx, "carry", "CARRY4");
    for (name, pins) in [("first", first_pins), ("second", second_pins)] {
        let net = flip_flop(&mut ctx, name);
        for pin in pins {
            common::sink(&mut ctx, net, carry, pin);
        }
    }
    pack_default(&mut ctx).expect("pack");
    let bel = ctx.bucket_bel_list(ctx.design.cell(carry).cell_type)[0];
    assert!(ctx.bind_bel(bel, carry, PlaceStrength::Weak));
    assert_eq!(ctx.is_bel_location_valid(bel), is_legal);
}

/// The packer of xc7 devices does not add a LUT for `DI0`, so it refuses what no route serves.
#[rstest]
#[case::a_net_on_each("first", "second", true)]
#[case::one_net_on_both("first", "first", false)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn the_xc7_packer_refuses_a_carry_with_two_nets_for_one_input(
    #[case] carry_in: &str,
    #[case] data: &str,
    #[case] is_refused: bool,
) {
    let mut ctx = common::xc7a50t();
    let carry = carry_chain(&mut ctx, 1, SelectSource::OwnLut)[0];
    let nets = ["first", "second"].map(|name| (name, flip_flop(&mut ctx, name)));
    let net_of = |wanted: &str| nets.iter().find(|&&(name, _)| name == wanted);
    for (pin, name) in [("CYINIT", carry_in), ("DI0", data)] {
        let &(_, net) = net_of(name).expect("the net exists");
        common::sink(&mut ctx, net, carry, pin);
    }
    let result = pack_default(&mut ctx);
    let refused = matches!(
        result,
        Err(PackerError::Cluster {
            fault: ClusterFault::Refused,
            ..
        })
    );
    assert_eq!(refused, is_refused, "{result:?}");
    assert_eq!(result.is_ok(), !is_refused);
}

/// `DI0` leaves the X input to `CYINIT` and gets its net from the LUT beside it.
#[rstest]
#[case::a_net_on_each(Some("carry_in"), "data", "SLICE_LUTX")]
#[case::one_net_on_both(Some("data"), "data", "SLICE_FFX")]
#[case::no_carry_in(None, "data", "SLICE_FFX")]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_carry_with_two_nets_for_one_input_packs_legally(
    #[case] carry_in: Option<&str>,
    #[case] data: &str,
    #[case] data_driver: &str,
) {
    let mut ctx = common::xc7a50t();
    let carry = carry_chain(&mut ctx, 1, SelectSource::OwnLut)[0];
    let data_net = flip_flop(&mut ctx, data);
    common::sink(&mut ctx, data_net, carry, "DI0");
    if let Some(name) = carry_in {
        let net = match name == data {
            true => data_net,
            false => flip_flop(&mut ctx, name),
        };
        common::sink(&mut ctx, net, carry, "CYINIT");
    }
    common::pack_over_links(&mut ctx).expect("pack");
    let net = ctx.design.cell(carry).port_net(ctx.id("DI0"));
    let driver = ctx.net(net.expect("DI0 is connected")).driver();
    let driver = driver.expect("DI0 is driven").cell;
    assert_eq!(ctx.cell(driver).cell_type(), data_driver);
    let root = ctx.design.cell(carry).cluster;
    bind_where_it_is_valid(&mut ctx, root.expect("the carry is clustered"));
    fixup_lut_pairs(&mut ctx);
    let select = ctx.design.cell(carry).port_net(ctx.id("S0"));
    let select = ctx.net(select.expect("S0 is connected")).driver();
    let select = select.expect("S0 is driven").cell;
    let shared = ctx.id("A1");
    let net_on = |cell| ctx.design.cell(cell).port_net(shared);
    let both = net_on(select).zip(net_on(driver));
    assert!(
        both.is_none_or(|(six, five)| six == five),
        "A1 has two nets"
    );
}
