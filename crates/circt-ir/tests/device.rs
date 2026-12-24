use std::iter::repeat_n;

use circt_ir::{Capacity, Dsps, Extent, NotXc7, Sites, TargetCosts, Xc7};
use rstest::rstest;

#[rstest]
#[case::both(8, 3, Ok(Xc7 { capacity: Capacity::new(Sites(4), Dsps(3)).unwrap() }))]
#[case::no_lut(0, 3, Err(NotXc7 { bel_type: "SLICE_LUTX" }))]
#[case::no_dsp(8, 0, Err(NotXc7 { bel_type: "DSP48E1_DSP48E1" }))]
fn capacity_comes_from_the_bels(
    #[case] half_luts: usize,
    #[case] dsps: usize,
    #[case] device: Result<Xc7, NotXc7>,
) {
    let bels = repeat_n("SLICE_LUTX", half_luts)
        .chain(repeat_n("DSP48E1_DSP48E1", dsps))
        .chain(["CARRY4"]);
    assert_eq!(Xc7::from_bel_types(bels), device);
}

#[rstest]
#[case::unsigned(Extent::unsigned(24), Extent::unsigned(17), 41, Some(1))]
#[case::signed(Extent::signed(25), Extent::signed(18), 43, Some(1))]
#[case::mixed(Extent::signed(25), Extent::unsigned(18), 43, Some(2))]
#[case::no_sign_bit_left(Extent::unsigned(25), Extent::unsigned(18), 43, Some(4))]
#[case::unused_top_tile(Extent::unsigned(32), Extent::unsigned(32), 32, Some(3))]
#[case::all_tiles(Extent::unsigned(32), Extent::unsigned(32), 64, Some(4))]
#[case::narrow_product(Extent::unsigned(4), Extent::unsigned(4), 8, None)]
#[case::one_bit(Extent::unsigned(16), Extent::unsigned(1), 17, None)]
fn multiplier_tiles_match_yosys(
    #[case] left: Extent,
    #[case] right: Extent,
    #[case] width: u32,
    #[case] dsps: Option<u64>,
) {
    let cost = Xc7::XC7A100T.multiplier(left, right, width);
    assert_eq!(cost.map(|cost| cost.dsps), dsps.map(Dsps));
}
