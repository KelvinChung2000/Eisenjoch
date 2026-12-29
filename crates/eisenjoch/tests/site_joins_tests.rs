mod common;

use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::netlist::{CellId, NetId};
use eisenjoch::packer::pack_default;
use rstest::rstest;

fn clocked_flip_flop(ctx: &mut Context, name: &str, data: NetId, clock: NetId) -> CellId {
    let cell = common::add_cell(ctx, name, "SLICE_FFX");
    common::sink(ctx, data, cell, "D");
    common::sink(ctx, clock, cell, "CK");
    cell
}

fn clocks(ctx: &mut Context) -> [NetId; 2] {
    ["clk_a", "clk_b"].map(|name| {
        let source = common::add_cell(ctx, &format!("{name}_source"), "BUFG_BUFG");
        let net = common::add_net(ctx, name);
        common::drive(ctx, net, source, "O");
        net
    })
}

fn joined_with(ctx: &Context, cell: CellId, others: &[CellId]) -> usize {
    let cluster_of = |cell: CellId| ctx.design.cell(cell).cluster;
    let cluster = cluster_of(cell);
    let joined = others
        .iter()
        .filter(|&&other| cluster.is_some() && cluster_of(other) == cluster);
    joined.count()
}

fn assert_cluster_fits(ctx: &mut Context, member: CellId) {
    let root = ctx
        .design
        .cell(member)
        .cluster
        .expect("the cell is clustered");
    let bels = ctx.bucket_bel_list(ctx.design.cell(root).cell_type);
    let legal = bels.iter().take(64).any(|&bel| {
        let Some(placement) = ctx.cluster_placement(root, bel) else {
            return false;
        };
        for &(cell, bel) in &placement {
            assert!(ctx.bind_bel(bel, cell, PlaceStrength::Weak));
        }
        let legal = placement
            .iter()
            .all(|&(_, bel)| ctx.is_bel_location_valid(bel));
        for (_, bel) in placement {
            ctx.unbind_bel(bel);
        }
        legal
    });
    assert!(legal, "no slot holds the cluster");
}

#[rstest]
#[case::one_flip_flop(1)]
#[case::only_one_of_two(2)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_lut_joins_one_flip_flop(#[case] flip_flops: usize) {
    let mut ctx = common::xc7a50t();
    let [clock, _] = clocks(&mut ctx);
    let lut = common::add_cell(&mut ctx, "lut", "SLICE_LUTX");
    let data = common::add_net(&mut ctx, "data");
    common::drive(&mut ctx, data, lut, "O6");
    let ffs: Vec<CellId> = (0..flip_flops)
        .map(|i| clocked_flip_flop(&mut ctx, &format!("ff{i}"), data, clock))
        .collect();
    pack_default(&mut ctx).expect("pack");
    assert_eq!(joined_with(&ctx, lut, &ffs), 1);
    assert_cluster_fits(&mut ctx, lut);
}

/// A slice has one clock, so the flip-flops of the other clock stay out.
#[rstest]
#[case::one_clock([0, 0, 0, 0], 4)]
#[case::two_clocks([0, 0, 1, 0], 3)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn carry_sums_join_the_flip_flops_that_share_a_clock(
    #[case] clock_of: [usize; 4],
    #[case] joined: usize,
) {
    let mut ctx = common::xc7a50t();
    let clocks = clocks(&mut ctx);
    let carry = common::add_cell(&mut ctx, "carry", "CARRY4");
    let mut ffs = Vec::new();
    for (letter, clock) in clock_of.into_iter().enumerate() {
        let select = common::add_net(&mut ctx, &format!("select{letter}"));
        let lut = common::add_cell(&mut ctx, &format!("lut{letter}"), "SLICE_LUTX");
        common::drive(&mut ctx, select, lut, "O6");
        common::sink(&mut ctx, select, carry, &format!("S{letter}"));
        let sum = common::add_net(&mut ctx, &format!("sum{letter}"));
        common::drive(&mut ctx, sum, carry, &format!("O{letter}"));
        let name = format!("ff{letter}");
        ffs.push(clocked_flip_flop(&mut ctx, &name, sum, clocks[clock]));
    }
    pack_default(&mut ctx).expect("pack");
    assert_eq!(joined_with(&ctx, carry, &ffs), joined);
    assert_cluster_fits(&mut ctx, carry);
}
