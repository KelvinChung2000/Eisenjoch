mod common;

use eisenjoch::chipdb::BelId;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::netlist::{CellId, Cluster, NetId};
use eisenjoch::packer::pack_default;
use eisenjoch::placer::electro_place::ElectroPlaceCfg;
use eisenjoch::placer::heap::{place_heap, PlacerHeapCfg};
use eisenjoch::placer::init::{initial_placement, initial_placement_topological};
use eisenjoch::placer::land_use::LandUseCfg;
use eisenjoch::placer::legalize::legalize;
use eisenjoch::placer::sa::PlacerSaCfg;
use eisenjoch::placer::{
    refine_placement, LegalizerKind, Placer, PlacerElectro, PlacerError, PlacerHeap, PlacerLandUse,
    PlacerPipeline, PlacerSa, RefineCfg,
};
use rstest::rstest;
use std::collections::{HashMap, HashSet};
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

const CLUSTERS: usize = 20;

/// Lone flip-flops, then LUTs that each have a flip-flop one slot up. The lone cells come
/// first, so they compete for the slots that the clusters need.
fn clusters_among_lone_ffs(lone: usize) -> Context {
    let mut ctx = common::make_example_context();
    let clock = common::add_net(&mut ctx, "clock");
    for i in 0..lone {
        let ff = common::add_cell(&mut ctx, &format!("lone{i}"), "DFF");
        common::sink(&mut ctx, clock, ff, "CLK");
    }
    let pairs: Vec<(CellId, CellId)> = (0..CLUSTERS)
        .map(|i| common::add_lut_into_ff(&mut ctx, &format!("lut{i}"), &format!("ff{i}")))
        .collect();
    for (i, &(_, ff)) in pairs.iter().enumerate() {
        let q = common::add_net(&mut ctx, &format!("q{i}"));
        common::drive(&mut ctx, q, ff, "Q");
        common::sink(&mut ctx, q, pairs[(i + 1) % CLUSTERS].0, "I[0]");
    }
    assert_eq!(common::cluster_lut_ff_pairs(&mut ctx), CLUSTERS);
    ctx.populate_bel_buckets();
    ctx
}

fn assert_clusters_hold(ctx: &Context, clusters: usize) {
    assert_eq!(ctx.design.clusters.len(), clusters);
    for &root in ctx.design.clusters.keys() {
        let bel_of = |cell| ctx.design.cell(cell).bel;
        let root_bel = bel_of(root).expect("the cluster root is placed");
        let placement = ctx
            .cluster_placement(root, root_bel)
            .expect("the cluster fits at its root");
        for (member, slot) in placement {
            assert_eq!(bel_of(member), Some(slot), "{}", ctx.cell(member).name());
        }
    }
}

fn sa_with_congestion(ctx: &mut Context) -> Result<(), PlacerError> {
    let cfg = PlacerSaCfg {
        cooling_rate: 0.9,
        congestion_weight: 1.0,
        ..PlacerSaCfg::default()
    };
    PlacerSa.place(ctx, &cfg)
}

fn land_use(ctx: &mut Context, legalization: LegalizerKind) -> Result<(), PlacerError> {
    let cfg = LandUseCfg {
        legalization,
        zone_w: 4,
        zone_h: 4,
        num_threads: 1,
        ..LandUseCfg::default()
    };
    PlacerLandUse.place(ctx, &cfg)
}

const TOWERS: usize = 4;

/// Lone flip-flops, then a ring of clusters of LUTs. A cluster fills `luts` slots in each of
/// `tiles` tiles, one tile above the other. Its last LUT drives the next cluster and its share
/// of the lone flip-flops.
fn towers_among_lone_ffs(tiles: i32, luts: i32, lone: usize) -> Context {
    let mut ctx = common::make_example_context();
    let lone_ffs: Vec<CellId> = (0..lone)
        .map(|i| common::add_cell(&mut ctx, &format!("lone{i}"), "DFF"))
        .collect();
    let slots: Vec<(i32, i32)> = (0..tiles)
        .flat_map(|dy| (0..luts).map(move |lut| (dy, 2 * lut)))
        .collect();
    let towers: Vec<Vec<CellId>> = (0..TOWERS)
        .map(|tower| add_tower(&mut ctx, tower, &slots))
        .collect();
    for (i, tower) in towers.iter().enumerate() {
        let net = common::add_net(&mut ctx, &format!("ring{i}"));
        common::drive(&mut ctx, net, tower[tower.len() - 1], "F");
        common::sink(&mut ctx, net, towers[(i + 1) % TOWERS][0], "I[0]");
        for &ff in lone_ffs.iter().skip(i).step_by(TOWERS) {
            common::sink(&mut ctx, net, ff, "D");
        }
    }
    ctx.populate_bel_buckets();
    ctx
}

fn add_tower(ctx: &mut Context, tower: usize, slots: &[(i32, i32)]) -> Vec<CellId> {
    let luts: Vec<CellId> = (0..slots.len())
        .map(|i| common::add_cell(ctx, &format!("tower{tower}_{i}"), "LUT6"))
        .collect();
    let mut cluster = Cluster::new(luts[0]);
    for (&lut, &(dy, dz)) in luts.iter().zip(slots) {
        ctx.design
            .cell_edit(lut)
            .set_cluster(Some(luts[0]))
            .set_constraints(0, dy, dz, false);
        if lut != luts[0] {
            cluster.add_member(lut);
            cluster.add_constrained_child(lut);
        }
    }
    ctx.design.clusters.insert(luts[0], cluster);
    luts
}

#[rstest]
fn land_use_keeps_each_tower_in_its_slots(
    #[values(LegalizerKind::PinAccess, LegalizerKind::Sorted)] legalization: LegalizerKind,
    #[values((1, 8), (2, 5), (3, 8), (4, 1))] (tiles, luts): (i32, i32),
    #[values(0, 60)] lone: usize,
) {
    let mut ctx = towers_among_lone_ffs(tiles, luts, lone);
    land_use(&mut ctx, legalization).expect("the design fits the fabric");
    PlacerPipeline::validate(&ctx).expect("every cell is placed");
    assert_clusters_hold(&ctx, TOWERS);
}

#[rstest]
#[case::topological_start(initial_placement_topological as InitBinder)]
#[case::heap(|ctx: &mut Context| heap(ctx, 1))]
#[case::sa(|ctx: &mut Context| sa(ctx, 1))]
#[case::sa_with_congestion(sa_with_congestion as InitBinder)]
#[case::electro(|ctx: &mut Context| electro(ctx, 1))]
fn placers_keep_each_cluster_in_its_slots(
    #[case] place: InitBinder,
    #[values(0, 30, 60)] lone: usize,
) {
    let mut ctx = clusters_among_lone_ffs(lone);
    place(&mut ctx).expect("the design fits the fabric");
    PlacerPipeline::validate(&ctx).expect("every cell is placed");
    assert_clusters_hold(&ctx, CLUSTERS);
}

#[rstest]
fn legalisers_keep_each_cluster_in_its_slots(
    #[values(
        LegalizerKind::PinAccess,
        LegalizerKind::Sorted,
        LegalizerKind::Ring,
        LegalizerKind::Bipartite,
        LegalizerKind::Greedy,
        LegalizerKind::Snap
    )]
    kind: LegalizerKind,
    #[values(0, 30, 60)] lone: usize,
) {
    let mut ctx = clusters_among_lone_ffs(lone);
    let cells: Vec<CellId> = ctx
        .design
        .iter_alive_cells()
        .filter(|&(id, cell)| cell.cluster.is_none_or(|root| root == id))
        .map(|(id, _)| id)
        .collect();
    let centre = vec![3.0; cells.len()];
    legalize(&mut ctx, &cells, &centre, &centre, kind).expect("the design fits the fabric");
    PlacerPipeline::validate(&ctx).expect("every cell is placed");
    assert_clusters_hold(&ctx, CLUSTERS);
}

/// A carry chain is such a cluster: its first cell is legal only beside the cell that drives it.
#[rstest]
fn the_sorted_legaliser_checks_a_cluster_once_all_of_it_is_bound(#[values(0, 30)] lone: usize) {
    let mut ctx = clusters_among_lone_ffs(lone);
    ctx.set_validity_check(Arc::new(|ctx: &Context, bel: BelId| {
        let is_lut = ctx.bel(bel).bel_type() == "LUT6" && !ctx.bel(bel).is_available();
        let beside = BelId::new(bel.tile(), bel.index() + 1);
        !is_lut || !ctx.bel(beside).is_available()
    }));
    let cells: Vec<CellId> = ctx.design.clusters.keys().copied().collect();
    let centre = vec![3.0; cells.len()];
    legalize(&mut ctx, &cells, &centre, &centre, LegalizerKind::Sorted)
        .expect("the design fits the fabric");
    assert_clusters_hold(&ctx, CLUSTERS);
}

/// The eight logic cells of a FABulous tile take `EN` from one wire and `SR` from another.
#[rstest]
fn a_shared_control_wire_carries_one_net(
    #[values(heap, sa, electro)] place: Place,
    #[values("EN", "SR")] pin: &str,
) {
    const NETS: usize = 3;
    let mut ctx = common::fixture_context("fabulous.bin");
    let nets: Vec<NetId> = (0..NETS)
        .map(|i| {
            let driver = common::add_cell(&mut ctx, &format!("driver{i}"), "FABULOUS_LC");
            let net = common::add_net(&mut ctx, &format!("control{i}"));
            common::drive(&mut ctx, net, driver, "O");
            net
        })
        .collect();
    let users: Vec<(CellId, NetId)> = (0..48)
        .map(|i| {
            let cell = common::add_cell(&mut ctx, &format!("user{i}"), "FABULOUS_LC");
            common::sink(&mut ctx, nets[i % NETS], cell, pin);
            (cell, nets[i % NETS])
        })
        .collect();
    pack_default(&mut ctx).expect("the design packs");
    place(&mut ctx, 1).expect("the design fits the fabric");
    refine_placement(&mut ctx, &RefineCfg::default()).expect("the placement refines");

    let mut net_of_tile = HashMap::new();
    for (cell, net) in users {
        let bel = ctx.design.cell(cell).bel.expect("the cell is placed");
        assert_eq!(*net_of_tile.entry(bel.tile()).or_insert(net), net);
    }
}
