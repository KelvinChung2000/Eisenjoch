use std::iter::repeat_n;

use circt_ir::{Capacity, Dsps, NotXc7, Sites, Xc7};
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
