mod common;

use eisenjoch::chipdb::BelId;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::placer::electro_place::ElectroPlaceCfg;
use eisenjoch::placer::heap::{place_heap, PlacerHeapCfg};
use eisenjoch::placer::init::{initial_placement, initial_placement_topological};
use eisenjoch::placer::sa::PlacerSaCfg;
use eisenjoch::placer::{Placer, PlacerElectro, PlacerError, PlacerHeap, PlacerPipeline, PlacerSa};
use rstest::rstest;
use std::collections::HashSet;
use std::sync::Arc;

type Place = fn(&mut Context, u64) -> Result<(), PlacerError>;

fn heap(ctx: &mut Context, seed: u64) -> Result<(), PlacerError> {
    let cfg = PlacerHeapCfg {
        seed,
        max_iterations: 5,
        ..PlacerHeapCfg::default()
    };
    PlacerHeap.place(ctx, &cfg)
}

fn sa(ctx: &mut Context, seed: u64) -> Result<(), PlacerError> {
    let cfg = PlacerSaCfg {
        seed,
        cooling_rate: 0.9,
        inner_iters_per_cell: 5,
        min_temp: 0.01,
        ..PlacerSaCfg::default()
    };
    PlacerSa.place(ctx, &cfg)
}

fn electro(ctx: &mut Context, seed: u64) -> Result<(), PlacerError> {
    let cfg = ElectroPlaceCfg {
        seed,
        max_iters: 10,
        legalize_interval: 2,
        ..ElectroPlaceCfg::default()
    };
    PlacerElectro.place(ctx, &cfg)
}

#[rstest]
fn every_cell_gets_its_own_bel(
    #[values(heap, sa, electro)] place: Place,
    #[values(0, 1, 2, 4)] cells: usize,
) {
    let mut ctx = common::make_context_with_cells(cells);
    place(&mut ctx, 42).expect("placement");
    let bels: HashSet<BelId> = bound_bels(&ctx).into_iter().collect();
    assert_eq!(bels.len(), cells);
}

#[rstest]
fn the_same_seed_gives_the_same_placement(#[values(heap, sa, electro)] place: Place) {
    let [first, second] = [(); 2].map(|()| {
        let mut ctx = common::make_context_with_cells(3);
        place(&mut ctx, 99).expect("placement");
        bound_bels(&ctx)
    });
    assert_eq!(first, second);
}

#[test]
fn default_heap_config() {
    let cfg = PlacerHeapCfg::default();
    assert_eq!(cfg.seed, 1);
    assert_eq!(cfg.max_iterations, 20);
    assert_eq!(cfg.solver_tolerance, 1e-5);
    assert_eq!(cfg.max_solver_iters, 100);
    assert_eq!(cfg.stall_limit, 5);
    assert_eq!(cfg.solved_legal_ratio, None);
    assert_eq!(cfg.alpha, 0.1);
    assert_eq!(cfg.solve_passes, 5);
    assert_eq!(cfg.initial_solve_rounds, 4);
}

#[test]
fn default_sa_config() {
    let cfg = PlacerSaCfg::default();
    assert_eq!(cfg.seed, 1);
    assert_eq!(cfg.cooling_rate, 0.995);
    assert_eq!(cfg.inner_iters_per_cell, 10);
    assert_eq!(cfg.initial_temp_factor, 1.5);
    assert_eq!(cfg.min_temp, 1e-6);
    assert_eq!(cfg.congestion_weight, 0.0);
}

#[test]
fn default_electro_config() {
    let cfg = ElectroPlaceCfg::default();
    assert_eq!(cfg.seed, 1);
    assert_eq!(cfg.wl_coeff, 0.5);
    assert_eq!(cfg.target_density, 1.0);
    assert_eq!(cfg.nesterov_step_size, 0.1);
    assert_eq!(cfg.max_iters, 500);
    assert_eq!(cfg.legalize_interval, 5);
}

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
    for bel in bound_bels(&ctx) {
        assert!(ctx.is_bel_location_valid(bel));
    }
}

type InitBinder = fn(&mut Context) -> Result<(), PlacerError>;

fn lut_tiles(ctx: &Context) -> Vec<i32> {
    let mut tiles: Vec<i32> = ctx
        .bels()
        .filter(|b| b.bel_type() == "LUT6")
        .map(|b| b.id().tile())
        .collect();
    tiles.dedup();
    tiles
}

fn bound_bels(ctx: &Context) -> Vec<BelId> {
    ctx.cells()
        .filter(eisenjoch::context::Cell::is_alive)
        .map(|c| c.bel_id().expect("every cell has a BEL"))
        .collect()
}

#[rstest]
#[case::random(initial_placement as InitBinder)]
#[case::topological(initial_placement_topological as InitBinder)]
fn init_binders_skip_bels_the_arch_refuses(
    #[case] bind: InitBinder,
    #[values(1, 4, 8)] cells: usize,
) {
    let mut ctx = common::make_example_context_with_cells(cells);
    let open_tile = *lut_tiles(&ctx)
        .last()
        .expect("example chipdb has LUT6 tiles");
    ctx.set_validity_check(Arc::new(move |_: &Context, bel: BelId| {
        bel.tile() == open_tile
    }));
    bind(&mut ctx).expect("init binding");
    for bel in bound_bels(&ctx) {
        assert_eq!(bel.tile(), open_tile, "cell bound to refused BEL {bel}");
    }
}

#[rstest]
#[case::random(initial_placement as InitBinder)]
#[case::topological(initial_placement_topological as InitBinder)]
fn init_binders_keep_earlier_bels_in_the_tile_valid(#[case] bind: InitBinder) {
    let mut ctx = common::make_example_context_with_cells(2);
    let open_tiles: Vec<i32> = lut_tiles(&ctx).into_iter().take(2).collect();
    ctx.set_validity_check(Arc::new(move |ctx: &Context, bel: BelId| {
        let loc = ctx.bel(bel).loc();
        open_tiles.contains(&bel.tile())
            && ctx
                .bels_by_tile(loc.x, loc.y)
                .into_iter()
                .filter(|other| other.index() > bel.index())
                .all(|other| ctx.bel(other).is_available())
    }));
    bind(&mut ctx).expect("init binding");
    for bel in bound_bels(&ctx) {
        assert!(
            ctx.is_bel_location_valid(bel),
            "cell left on invalid BEL {bel}"
        );
    }
}

#[rstest]
#[case::random(initial_placement as InitBinder)]
#[case::topological(initial_placement_topological as InitBinder)]
fn init_binders_name_the_cell_no_valid_bel_accepts(#[case] bind: InitBinder) {
    let mut ctx = common::make_example_context_with_cells(1);
    ctx.set_validity_check(Arc::new(|_: &Context, _: BelId| false));
    let err = bind(&mut ctx).expect_err("init bound a cell the arch refuses everywhere");
    assert_eq!(
        err.to_string(),
        "Initial placement failed: could not place cell cell_0: no free BEL of its type leaves its tile valid"
    );
}
