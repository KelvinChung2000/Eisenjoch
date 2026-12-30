mod common;

use eisenjoch::chipdb::BelId;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::{BucketPin, Context, SiteRouter};
use eisenjoch::packer::{GND_NET, VCC_NET};
use rstest::rstest;
use std::collections::BTreeSet;
use std::sync::Arc;

const FF_D: (&str, &str) = ("SLICE_FFX", "D");
const FF_CE: (&str, &str) = ("SLICE_FFX", "CE");
const CARRY_DI: (&str, &str) = ("CARRY4", "DI0");
const CARRY_INIT: (&str, &str) = ("CARRY4", "CYINIT");
const MUX_SELECT: (&str, &str) = ("SELMUX2_1", "S0");
const DSP_MODE: (&str, &str) = ("DSP48E1_DSP48E1", "OPMODE3");

fn xc7a50t() -> Context {
    let mut ctx = common::xc7a50t();
    ctx.populate_bel_buckets();
    let router = SiteRouter::new(&ctx);
    ctx.set_site_router(Arc::new(router));
    ctx
}

fn kinds(ctx: &Context, names: &[(&str, &str)]) -> BTreeSet<BucketPin> {
    let kind = |&(bucket, pin): &(&str, &str)| BucketPin {
        bucket: ctx.id(bucket),
        pin: ctx.id(pin),
    };
    names.iter().map(kind).collect()
}

#[rstest]
#[case::flip_flops_compete_for_x(&[FF_D], vec![vec![FF_D]])]
#[case::carry_data_takes_x_too(&[FF_D, CARRY_DI], vec![vec![FF_D, CARRY_DI]])]
#[case::routed_carry_in_takes_x_too(&[FF_D, CARRY_INIT], vec![vec![FF_D, CARRY_INIT]])]
#[case::enables_have_their_own_inputs(&[FF_D, FF_CE], vec![vec![FF_D], vec![FF_CE]])]
#[case::one_mux_select_per_input(&[MUX_SELECT, CARRY_DI], vec![vec![MUX_SELECT, CARRY_DI]])]
#[case::a_dsp_pin_has_its_own_input(&[DSP_MODE], vec![])]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn pins_that_can_run_out_of_site_inputs_share_a_pool(
    #[case] used: &[(&str, &str)],
    #[case] pools: Vec<Vec<(&str, &str)>>,
) {
    let ctx = xc7a50t();
    let inputs = ctx.site_inputs().expect("the site router is set");
    let found = inputs.pools(&kinds(&ctx, used)).into_iter();
    let found: BTreeSet<_> = found.map(|pool| pool.kinds).collect();
    let expected: BTreeSet<_> = pools.iter().map(|pool| kinds(&ctx, pool)).collect();
    assert_eq!(found, expected);
}

/// A net from outside the tile, or the output of the LUT on the BEL.
#[derive(Clone, Copy, Debug)]
enum Source {
    Outside(&'static str),
    Lut(&'static str),
}

#[rstest]
#[case::empty(&[], 8)]
#[case::net_from_outside(&[("AFF", Source::Outside("a"))], 7)]
#[case::two_nets(&[("AFF", Source::Outside("a")), ("BFF", Source::Outside("b"))], 6)]
#[case::one_net_for_a_letter(&[("AFF", Source::Outside("a")), ("A5FF", Source::Outside("a"))], 7)]
#[case::from_its_own_lut(&[("AFF", Source::Lut("A6LUT"))], 8)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_bound_flip_flop_takes_an_x_input_for_a_net_from_outside(
    #[case] ffs: &[(&str, Source)],
    #[case] free: usize,
) {
    let mut ctx = xc7a50t();
    let bel = |ctx: &Context, name: &str| -> BelId {
        let bel = ctx
            .chipdb()
            .bel_by_name(&format!("X13Y10/SLICE_X0Y0.{name}"));
        bel.expect("BEL exists")
    };
    let tile = bel(&ctx, "AFF").tile();
    for &(ff_bel, source) in ffs {
        let ff = common::add_cell(&mut ctx, ff_bel, "SLICE_FFX");
        let (name, driver_bel) = match source {
            Source::Outside(net) => (net, None),
            Source::Lut(lut) => (lut, Some(lut)),
        };
        let known = ctx.design.net_by_name(ctx.id(name));
        let net = known.unwrap_or_else(|| {
            let net = common::add_net(&mut ctx, name);
            let lut = common::add_cell(&mut ctx, &format!("{name}_driver"), "SLICE_LUTX");
            common::drive(&mut ctx, net, lut, "O6");
            if let Some(lut_bel) = driver_bel {
                let at = bel(&ctx, lut_bel);
                assert!(ctx.bind_bel(at, lut, PlaceStrength::Fixed));
            }
            net
        });
        common::sink(&mut ctx, net, ff, "D");
        let at = bel(&ctx, ff_bel);
        assert!(ctx.bind_bel(at, ff, PlaceStrength::Fixed));
    }
    let inputs = ctx.site_inputs().expect("the site router is set");
    let pools = inputs.pools(&kinds(&ctx, &[FF_D]));
    let [pool] = pools.as_slice() else {
        panic!("flip-flop D pins have one pool, not {pools:?}");
    };
    assert_eq!(inputs.free(&ctx, tile, pool), free);
}

#[rstest]
#[case::ground_on_carry_in(CARRY_INIT, Some(GND_NET), 0)]
#[case::power_on_carry_in(CARRY_INIT, Some(VCC_NET), 0)]
#[case::signal_on_carry_in(CARRY_INIT, None, 1)]
#[case::power_on_an_enable(FF_CE, Some(VCC_NET), 0)]
#[case::ground_on_an_enable(FF_CE, Some(GND_NET), 1)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_pin_with_a_tied_wire_for_its_constant_needs_no_site_input(
    #[case] (user_type, pin): (&str, &str),
    #[case] constant: Option<&str>,
    #[case] needs: usize,
) {
    let mut ctx = xc7a50t();
    let net = if let Some(name) = constant {
        let net = ctx.design.net_by_name(ctx.id(name));
        net.expect("the packer adds the constant nets")
    } else {
        let net = common::add_net(&mut ctx, "net");
        let driver = common::add_cell(&mut ctx, "driver", "SLICE_FFX");
        common::drive(&mut ctx, net, driver, "Q");
        net
    };
    let user = common::add_cell(&mut ctx, "user", user_type);
    common::sink(&mut ctx, net, user, pin);
    let user_bel = ctx.bucket_bel_list(ctx.id(user_type))[0];
    let inputs = ctx.site_inputs().expect("the site router is set");
    assert_eq!(inputs.needs(&ctx, &[(user, user_bel)]).len(), needs);
}
