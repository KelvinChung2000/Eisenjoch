mod common;

use eisenjoch::placer::heap::{HeapState, PlacerHeapCfg};
use rstest::rstest;

#[test]
fn spreading_no_cells() {
    let ctx = common::make_context();
    let mut state = HeapState::new(&ctx, &PlacerHeapCfg::default()).unwrap();
    assert!(state.spread(&ctx).unwrap().is_empty());
}

#[rstest]
#[case::one_per_tile(&[(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)], 0)]
#[case::three_stacked(&[(0.0, 0.0), (0.0, 0.0), (0.0, 0.0)], 2)]
#[case::four_stacked(&[(0.4, 0.2), (0.1, 0.3), (0.2, 0.1), (0.3, 0.4)], 3)]
fn spreading_leaves_no_overfilled_tile(#[case] positions: &[(f64, f64)], #[case] before: usize) {
    let ctx = common::make_context_with_cells(positions.len());
    let mut state = HeapState::new(&ctx, &PlacerHeapCfg::default()).unwrap();
    state.cell_x = positions.iter().map(|p| p.0).collect();
    state.cell_y = positions.iter().map(|p| p.1).collect();
    let [bucket] = state.spread(&ctx).unwrap()[..] else {
        panic!("one bucket of LUT6 cells");
    };
    assert_eq!(bucket.before.max_tile, before);
    assert_eq!(bucket.after.max_tile, 0);
    let mut tiles: Vec<(f64, f64)> = state
        .cell_x
        .iter()
        .copied()
        .zip(state.cell_y.iter().copied())
        .collect();
    tiles.sort_by(|a, b| a.partial_cmp(b).unwrap());
    tiles.dedup();
    assert_eq!(tiles.len(), positions.len());
}
