mod common;

use eisenjoch::chipdb::Loc;
use eisenjoch::context::{BucketPin, Context};
use rstest::rstest;

type PinName = (&'static str, &'static str);

fn pin(ctx: &Context, (bucket, pin): PinName) -> BucketPin {
    BucketPin {
        bucket: ctx.id(bucket),
        pin: ctx.id(pin),
    }
}

#[rstest]
#[case::carry_select_from_its_lut(("SLICE_LUTX", "O6"), ("CARRY4", "S1"), &[Loc::new(0, 0, -1)])]
#[case::carry_in_from_the_slice_below(("CARRY4", "CO3"), ("CARRY4", "CIN"), &[Loc::new(0, -1, 0), Loc::new(0, -2, 0)])]
#[case::flip_flop_from_its_lut(("SLICE_LUTX", "O6"), ("SLICE_FFX", "D"), &[Loc::new(0, 0, 2)])]
#[case::dsp_cascade(("DSP48E1_DSP48E1", "PCOUT0"), ("DSP48E1_DSP48E1", "PCIN0"), &[Loc::new(0, 0, 19), Loc::new(0, -5, -19), Loc::new(0, -6, -19)])]
#[case::flip_flop_to_flip_flop(("SLICE_FFX", "Q"), ("SLICE_FFX", "D"), &[])]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_link_has_the_offsets_of_its_wires(
    #[case] driver: PinName,
    #[case] user: PinName,
    #[case] offsets: &[Loc],
) {
    let ctx = common::xc7a50t();
    let links = ctx.site_links().expect("the packer sets the site router");
    let links = links.between(pin(&ctx, driver), pin(&ctx, user));
    let found: Vec<Loc> = links.map(|link| link.offset).collect();
    assert_eq!(found, offsets);
}

#[rstest]
#[case::carry_select(("CARRY4", "S0"), true)]
#[case::carry_in(("CARRY4", "CIN"), true)]
#[case::carry_data(("CARRY4", "DI0"), false)]
#[case::carry_init(("CARRY4", "CYINIT"), false)]
#[case::flip_flop_data(("SLICE_FFX", "D"), false)]
#[case::dsp_cascade(("DSP48E1_DSP48E1", "PCIN0"), true)]
#[ignore = "needs XC7A50T_CHIPDB and XILINX_CONSTIDS"]
fn a_pin_that_no_tile_routing_reaches_is_captive(#[case] user: PinName, #[case] captive: bool) {
    let ctx = common::xc7a50t();
    let links = ctx.site_links().expect("the packer sets the site router");
    assert_eq!(links.captive_pins().contains(&pin(&ctx, user)), captive);
}
