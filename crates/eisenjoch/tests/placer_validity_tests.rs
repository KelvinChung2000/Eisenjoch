mod common;

use eisenjoch::chipdb::BelId;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::placer::heap::{place_heap, PlacerHeapCfg};
use eisenjoch::placer::PlacerPipeline;
use rstest::rstest;
use std::sync::Arc;

#[rstest]
#[case(0)]
#[case(1)]
#[case(2)]
fn validate_rejects_cells_the_arch_refuses(#[case] rejected: usize) {
    let mut ctx = common::make_context_with_cells(2);
    let bels: Vec<BelId> = ctx.bels().map(|b| b.id()).take(2).collect();
    let cells: Vec<_> = ctx
        .design
        .iter_alive_cells()
        .map(|(ci, _)| ci)
        .take(2)
        .collect();
    for (&bel, &cell) in bels.iter().zip(&cells) {
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Placer));
    }

    let refused: Vec<BelId> = bels.iter().copied().take(rejected).collect();
    ctx.set_validity_check(Arc::new(move |_: &Context, bel: BelId| {
        !refused.contains(&bel)
    }));

    match PlacerPipeline::validate(&ctx) {
        Ok(()) => assert_eq!(rejected, 0, "validation passed an illegal placement"),
        Err(e) => {
            let text = e.to_string();
            assert!(
                text.contains(&format!("{rejected} cell(s) sit on a bel the arch rejects")),
                "unexpected error: {text}"
            );
        }
    }
}

#[rstest]
#[case(2)]
#[case(4)]
fn heap_placement_satisfies_the_arch(#[case] cells: usize) {
    let mut ctx = common::make_context_with_cells(cells);
    ctx.set_validity_check(Arc::new(|_: &Context, _: BelId| true));
    place_heap(&mut ctx, &PlacerHeapCfg::default()).expect("heap placement");
    for cell in ctx.cells().filter(|c| c.is_alive()) {
        let bel = cell.bel_id().expect("every cell placed");
        assert!(ctx.is_bel_location_valid(bel));
    }
}
