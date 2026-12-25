mod common;

use eisenjoch::context::Context;
use eisenjoch::netlist::{Rect, RegionConstraint};
use eisenjoch::placer::heap::PlacerHeapCfg;
use eisenjoch::placer::init::initial_placement;
use eisenjoch::placer::sa::PlacerSaCfg;
use eisenjoch::placer::{Placer, PlacerError, PlacerHeap, PlacerSa};
use rstest::rstest;

#[rstest]
#[case::low_corner(1, 2, true)]
#[case::high_corner(5, 6, true)]
#[case::middle(3, 4, true)]
#[case::left(0, 4, false)]
#[case::right(6, 4, false)]
#[case::below(3, 1, false)]
#[case::above(3, 7, false)]
fn rect_contains_its_edges(#[case] x: i32, #[case] y: i32, #[case] inside: bool) {
    assert_eq!(Rect::new(1, 2, 5, 6).contains(x, y), inside);
}

#[test]
fn rect_area() {
    assert_eq!(Rect::new(0, 0, 3, 3).area(), 16);
}

#[test]
fn region_is_the_union_of_its_rects() {
    let ctx = common::make_context();
    let mut region = RegionConstraint::new(ctx.id("test_region"));
    assert_eq!(region.bounding_box(), None);
    region.rects.push(Rect::new(0, 0, 0, 0));
    region.rects.push(Rect::new(1, 1, 1, 1));

    assert!(region.contains(0, 0));
    assert!(region.contains(1, 1));
    assert!(!region.contains(1, 0));
    assert!(!region.contains(0, 1));
    assert_eq!(region.bounding_box(), Some(Rect::new(0, 0, 1, 1)));
}

#[test]
fn design_add_and_lookup_region() {
    let mut ctx = common::make_context();
    let name = ctx.id("pblock_0");
    let idx = ctx.design.add_region(name);
    assert_eq!(idx, 0);

    ctx.design.region_mut(idx).rects.push(Rect::new(0, 0, 1, 1));
    assert_eq!(ctx.design.region(idx).rects.len(), 1);
    assert_eq!(ctx.design.region_by_name(name), Some(0));
}

fn heap(ctx: &mut Context) -> Result<(), PlacerError> {
    PlacerHeap.place(ctx, &PlacerHeapCfg::default())
}

fn sa(ctx: &mut Context) -> Result<(), PlacerError> {
    PlacerSa.place(ctx, &PlacerSaCfg::default())
}

fn add_one_tile_region(ctx: &mut Context, x: i32, y: i32) -> u32 {
    let region = ctx.design.add_region(ctx.id("one_tile"));
    let rects = &mut ctx.design.region_mut(region).rects;
    rects.push(Rect::new(x, y, x, y));
    region
}

#[rstest]
fn a_constrained_cell_lands_in_its_region(
    #[values(initial_placement, heap, sa)] place: fn(&mut Context) -> Result<(), PlacerError>,
    #[values((0, 0), (1, 1))] tile: (i32, i32),
) {
    let mut ctx = common::make_context_with_cells(2);
    let region = add_one_tile_region(&mut ctx, tile.0, tile.1);
    let cell = ctx.design.cell_by_name(ctx.id("cell_0")).expect("cell_0");
    ctx.design.cell_edit(cell).set_region(Some(region));

    place(&mut ctx).expect("placement");

    let loc = ctx.cell_loc(cell).expect("cell_0 is placed");
    assert_eq!((loc.x, loc.y), tile);
}

#[test]
fn is_bel_in_region() {
    let mut ctx = common::make_context();
    let region = add_one_tile_region(&mut ctx, 0, 0);
    let (inside, outside): (Vec<_>, Vec<_>) = ctx
        .bels()
        .partition(|bel| ctx.is_bel_in_region(bel.id(), region));
    assert!(!inside.is_empty() && !outside.is_empty());
    assert!(inside
        .iter()
        .all(|bel| (bel.loc().x, bel.loc().y) == (0, 0)));
}
