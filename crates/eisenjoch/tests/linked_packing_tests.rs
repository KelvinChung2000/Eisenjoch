mod common;

use eisenjoch::chipdb::Loc;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::netlist::{CellId, NetId, Property};
use eisenjoch::packer::carry_outputs::separate_carry_outputs;
use eisenjoch::packer::linked::{pack_linked_cells, LinkedPacking};
use eisenjoch::packer::PackerError;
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

fn pack_over_links(ctx: &mut Context) -> Result<LinkedPacking, PackerError> {
    separate_carry_outputs(ctx);
    let links = ctx.site_links().expect("the packer sets the site router");
    pack_linked_cells(ctx, &links)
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
    pack_over_links(&mut ctx).expect("pack");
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
    pack_over_links(&mut ctx).expect("pack");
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
    let error = pack_over_links(&mut ctx).expect_err("one CO3 wire reaches one CIN");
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
