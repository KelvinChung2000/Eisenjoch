//! Unit tests for the DCD loop and its solves.

use super::bresenham::*;
use super::dist_cache::*;
use super::evaluate::*;
use super::net_info::*;
use super::solve::*;
use super::sweep::*;
use super::*;
use crate::placer::opt_trans::path_solver::PathSolverWorkspace;

mod softmin_tests {
    use super::SoftminAccumulator;

    #[test]
    fn collapses_to_argmin_at_large_theta() {
        // Three probes, distinct costs. theta=1000 forces softmin ≈ argmin.
        let mut acc = SoftminAccumulator::new(1000.0);
        acc.observe(5, 5, 10.0);
        acc.observe(10, 10, 1.0); // unique min
        acc.observe(0, 0, 5.0);
        let (fx, fy) = acc.softmin_continuous();
        assert!((fx - 10.0).abs() < 1e-6, "fx={}", fx);
        assert!((fy - 10.0).abs() < 1e-6, "fy={}", fy);
        assert_eq!(acc.argmin(), (10, 10));
    }

    #[test]
    fn averages_symmetric_bimodal_at_small_theta() {
        // Two equal-cost probes 10 tiles apart. Softmin should land at midpoint.
        let mut acc = SoftminAccumulator::new(0.1);
        acc.observe(0, 0, 3.0);
        acc.observe(10, 10, 3.0);
        let (fx, fy) = acc.softmin_continuous();
        assert!((fx - 5.0).abs() < 1e-9, "fx={}", fx);
        assert!((fy - 5.0).abs() < 1e-9, "fy={}", fy);
    }

    #[test]
    fn ignores_infinite_cost_probes() {
        // INF probes represent invalid tiles — must not pollute softmin.
        let mut acc = SoftminAccumulator::new(0.5);
        acc.observe(0, 0, f64::INFINITY);
        acc.observe(7, 3, 2.0);
        acc.observe(9, 9, f64::INFINITY);
        let (fx, fy) = acc.softmin_continuous();
        assert!((fx - 7.0).abs() < 1e-9);
        assert!((fy - 3.0).abs() < 1e-9);
        assert_eq!(acc.argmin(), (7, 3));
    }

    #[test]
    fn empty_observation_returns_argmin_seed() {
        // If nothing finite is observed, softmin_continuous falls back to best.
        let mut acc = SoftminAccumulator::new(0.5);
        acc.best_x = 4;
        acc.best_y = 6;
        acc.observe(1, 1, f64::INFINITY);
        let (fx, fy) = acc.softmin_continuous();
        assert!((fx - 4.0).abs() < 1e-9);
        assert!((fy - 6.0).abs() < 1e-9);
    }

    #[test]
    fn running_anchor_stays_stable_under_descending_costs() {
        // Feed probes in descending cost order; the anchor rescale must keep
        // the weighted mean exact.
        let probes: Vec<(i32, i32, f64)> =
            vec![(0, 0, 20.0), (10, 0, 5.0), (10, 10, 2.0), (0, 10, 2.0)];
        // Reference: recompute softmin with the standard two-pass LSE.
        let theta = 0.3;
        let c_min = probes
            .iter()
            .map(|&(_, _, c)| c)
            .fold(f64::INFINITY, f64::min);
        let mut ref_sw = 0.0;
        let mut ref_sx = 0.0;
        let mut ref_sy = 0.0;
        for &(gx, gy, c) in &probes {
            let w = (-theta * (c - c_min)).exp();
            ref_sw += w;
            ref_sx += w * gx as f64;
            ref_sy += w * gy as f64;
        }
        let ref_fx = ref_sx / ref_sw;
        let ref_fy = ref_sy / ref_sw;

        let mut acc = SoftminAccumulator::new(theta);
        for &(gx, gy, c) in &probes {
            acc.observe(gx, gy, c);
        }
        let (fx, fy) = acc.softmin_continuous();
        assert!((fx - ref_fx).abs() < 1e-9, "fx={} ref={}", fx, ref_fx);
        assert!((fy - ref_fy).abs() < 1e-9, "fy={} ref={}", fy, ref_fy);
    }
}

mod hardening_tests {
    use super::*;
    use crate::placer::opt_trans::network::{
        hist_to_int, Direction, FlatAdjacency, Node, Pipe, PipeType, TileGrid, DIST_SCALE,
    };
    use crate::placer::opt_trans::tile_cache::{rebuild_span_cost_table, SpanCostTable};

    /// `n`-node horizontal chain with one pipe per adjacent pair. Every pipe
    /// shares tile type, span, capacity and base cost, so they all collapse
    /// into a single `SpanCostTable` bucket — which is exactly the condition
    /// under which a per-pipe term can silently vanish.
    pub(super) fn chain(n: usize, capacity: f64, net_count: f64) -> PipeNetwork {
        let nodes: Vec<Node> = (0..n)
            .map(|i| Node {
                tile_x: i as i32,
                tile_y: 0,
                pressure: 0.0,
            })
            .collect();
        let pipes: Vec<Pipe> = (0..n - 1)
            .map(|i| Pipe {
                from: i as u32,
                to: i as u32 + 1,
                base_resistance: 1.0,
                capacity,
                net_count,
                eff_conductance: 1.0,
                pipe_type: PipeType::InterTile(Direction::East),
            })
            .collect();
        let pipe_costs: Vec<f64> = pipes.iter().map(|p| p.base_resistance).collect();
        let pipe_costs_int: Vec<u32> = pipe_costs
            .iter()
            .map(|&c| ((c * DIST_SCALE).round() as u32).max(1))
            .collect();
        let n_pipes = pipes.len();
        let tile_grid = TileGrid::build(&pipes, &nodes, n as i32, 1);
        let flat_adjacency = FlatAdjacency::build(nodes.len(), &pipes);
        PipeNetwork {
            nodes,
            pipes,
            pipe_history: vec![0.0; n_pipes],
            pipe_costs,
            pipe_costs_int,
            span_cost_table: SpanCostTable::disabled(),
            flat_adjacency,
            tile_templates: std::sync::Arc::new(Vec::new()),
            tile_grid,
            tile_type_by_node: vec![0; n],
            width: n as i32,
            height: 1,
            x0: 0,
            y0: 0,
            zero_bel_tiles: 0,
            total_bels: 0,
            coarsen: 1,
        }
    }

    /// `eff_capacity` for a span-1 pipe: nominal × borrow_slack(1) = ×1.25.
    const SPAN1_SLACK: f64 = 1.25;

    #[test]
    fn history_grows_only_above_effective_capacity() {
        // eff_cap = 10 × 1.25 = 12.5. Raw usage below that must not register.
        let cases: &[(f64, bool)] = &[
            (0.0, false),
            (10.0, false),
            (12.5, false),
            (12.6, true),
            (25.0, true),
        ];
        for &(usage, expect_growth) in cases {
            let mut net = chain(2, 10.0, usage);
            update_pipe_history(&mut net, &[usage], 0.1);
            let h = net.pipe_history[0];
            assert_eq!(
                h > 0.0,
                expect_growth,
                "usage={} eff_cap={} gave h={}",
                usage,
                10.0 * SPAN1_SLACK,
                h
            );
        }
    }

    #[test]
    fn history_is_monotone_and_never_decays() {
        // Alternating overflow / no-overflow iters. History must be
        // non-decreasing throughout and strictly greater at the end than
        // after the first overflow — a decaying term would fail both.
        let mut net = chain(2, 10.0, 0.0);
        let schedule = [25.0, 0.0, 0.0, 25.0, 0.0, 0.0, 0.0];
        let mut prev = 0.0;
        let mut after_first_overflow = None;
        for (i, &u) in schedule.iter().enumerate() {
            update_pipe_history(&mut net, &[u], 0.1);
            let h = net.pipe_history[0];
            assert!(h >= prev, "iter {}: history fell {} -> {}", i, prev, h);
            if i == 0 {
                after_first_overflow = Some(h);
            }
            prev = h;
        }
        let first = after_first_overflow.unwrap();
        assert!(first > 0.0);
        // Six quiet-or-overflow iters later it must have grown, not decayed.
        assert!(
            prev > first,
            "final {} did not exceed first {}",
            prev,
            first
        );
    }

    #[test]
    fn zero_step_disables_the_term_entirely() {
        let mut net = chain(2, 1.0, 100.0);
        update_pipe_history(&mut net, &[100.0], 0.0);
        assert_eq!(net.pipe_history[0], 0.0);
    }

    #[rstest::rstest]
    #[case::low_usage_first(0.6, 1.4)]
    #[case::high_usage_first(1.4, 0.6)]
    fn span_cost_table_entry_ignores_pipe_order(#[case] first: f64, #[case] second: f64) {
        let mut net = chain(3, 1.0, 0.0);
        net.pipes[0].net_count = first;
        net.pipes[1].net_count = second;
        rebuild_span_cost_table(&mut net, &ResistanceModel);
        assert_eq!(
            net.span_cost_table.pipe_entry[0],
            net.span_cost_table.pipe_entry[1]
        );
        let mut rounded = net.pipes[0].clone();
        rounded.net_count = 1.0;
        let want = ResistanceModel.effective_resistance(&rounded);
        assert!(
            (net.pipe_cost(0) - want).abs() < 1e-12,
            "{} vs {want}",
            net.pipe_cost(0)
        );
    }

    /// Two pipes identical in every `TileSpanCostKey` field share a
    /// `SpanCostTable` entry; history must survive as a per-pipe addend on the
    /// packed edge arrays Dijkstra reads.
    #[test]
    fn history_survives_span_cost_table_bucketing() {
        for enable_table in [false, true] {
            let mut net = chain(3, 10.0, 4.0);
            net.pipe_history[0] = 0.7;
            net.pipe_history[1] = 0.0;
            if enable_table {
                rebuild_span_cost_table(&mut net, &ResistanceModel);
                // Precondition: both pipes really did land in one bucket.
                assert_eq!(
                    net.span_cost_table.pipe_entry[0], net.span_cost_table.pipe_entry[1],
                    "fixture no longer collides; the test has stopped testing anything"
                );
            }
            net.refresh_flat_edge_costs();

            let c0 = net.pipe_cost(0);
            let c1 = net.pipe_cost(1);
            assert!(
                (c0 - c1 - 0.7).abs() < 1e-9,
                "table={}: pipe_cost gap {} != 0.7",
                enable_table,
                c0 - c1
            );

            // And the same gap must appear in the packed per-edge arrays.
            let edge_of = |pidx: u32| {
                net.flat_adjacency
                    .pipe_idx
                    .iter()
                    .position(|&p| p == pidx)
                    .expect("pipe missing from flat adjacency")
            };
            let e0 = edge_of(0);
            let e1 = edge_of(1);
            let gap_int =
                net.flat_adjacency.cost_int[e0] as i64 - net.flat_adjacency.cost_int[e1] as i64;
            assert_eq!(
                gap_int,
                hist_to_int(0.7) as i64,
                "table={}: edge cost_int gap {} != {}",
                enable_table,
                gap_int,
                hist_to_int(0.7)
            );
        }
    }

    #[test]
    fn zero_history_adds_exactly_zero_cost() {
        // No `max(1)` floor on the history quantization — otherwise every
        // edge in the graph would silently gain a unit of cost.
        assert_eq!(hist_to_int(0.0), 0);
        assert_eq!(hist_to_int(-1.0), 0);
        assert_eq!(hist_to_int(1.0), DIST_SCALE as u32);
    }

    #[test]
    fn network_reset_clears_history() {
        let mut net = chain(2, 10.0, 0.0);
        update_pipe_history(&mut net, &[25.0], 0.1);
        assert!(net.pipe_history[0] > 0.0);
        net.reset();
        assert_eq!(net.pipe_history[0], 0.0);
    }
}

mod driver_hole_tests {
    use super::*;
    use crate::placer::opt_trans::network::{
        Direction, FlatAdjacency, Node, Pipe, PipeType, TileGrid,
    };
    use crate::placer::opt_trans::tile_cache::SpanCostTable;

    pub(super) const GRID_W: i32 = 8;
    const H: i32 = 1;

    pub(super) fn line_network() -> PipeNetwork {
        let n = (GRID_W * H) as usize;
        let nodes: Vec<Node> = (0..n)
            .map(|i| Node {
                tile_x: i as i32,
                tile_y: 0,
                pressure: 0.0,
            })
            .collect();
        let pipes: Vec<Pipe> = (0..n - 1)
            .map(|i| Pipe {
                from: i as u32,
                to: i as u32 + 1,
                base_resistance: 1.0,
                capacity: 10.0,
                net_count: 0.0,
                eff_conductance: 1.0,
                pipe_type: PipeType::InterTile(Direction::East),
            })
            .collect();
        let n_pipes = pipes.len();
        let pipe_costs = vec![1.0; n_pipes];
        let pipe_costs_int = vec![100u32; n_pipes];
        let tile_grid = TileGrid::build(&pipes, &nodes, GRID_W, H);
        let flat_adjacency = FlatAdjacency::build(nodes.len(), &pipes);
        PipeNetwork {
            nodes,
            pipes,
            pipe_history: vec![0.0; n_pipes],
            pipe_costs,
            pipe_costs_int,
            span_cost_table: SpanCostTable::disabled(),
            flat_adjacency,
            tile_templates: std::sync::Arc::new(Vec::new()),
            tile_grid,
            tile_type_by_node: vec![0; n],
            width: GRID_W,
            height: H,
            x0: 0,
            y0: 0,
            zero_bel_tiles: 0,
            total_bels: n,
            coarsen: 1,
        }
    }

    /// One net: cell 0 drives, two fixed sinks parked at x=6 and x=7.
    pub(super) fn driver_net() -> Vec<NetInfo> {
        vec![NetInfo {
            net_id: NetId::from_raw(0),
            debug_name: Arc::from("n"),
            pin_src: vec![
                PinSource::Movable {
                    idx: 0,
                    off_x: 0.0,
                    off_y: 0.0,
                },
                PinSource::Fixed { x: 6.0, y: 0.0 },
                PinSource::Fixed { x: 7.0, y: 0.0 },
            ],
            pins: vec![
                PinNode {
                    node: 0,
                    cell_idx: Some(0),
                    is_driver: true,
                    is_fixed: false,
                },
                PinNode {
                    node: 6,
                    cell_idx: None,
                    is_driver: false,
                    is_fixed: true,
                },
                PinNode {
                    node: 7,
                    cell_idx: None,
                    is_driver: false,
                    is_fixed: true,
                },
            ],
            has_fixed_pin: true,
        }]
    }

    #[test]
    fn sparse_probe_matches_exhaustive_probe_with_tied_costs() {
        let network = line_network();
        let mut nets = driver_net();
        nets[0].pins[1].cell_idx = Some(1);
        let mut cache = DistCache::new(1, network.num_nodes());
        cache.row_mut(0).extend([(6, 1.0), (2, 1.0)]);
        let cfg = OptTransPlacerCfg::default();
        let validity = CellValidityMask::all_valid(2, GRID_W, H);
        let ctx = Context::new(crate::chipdb::testutil::make_test_chipdb());
        let mux = MuxSlotTracker::build(&ctx, &[], 0, 0);
        let probe = |stats| {
            fullscan_sweep_probe(
                1,
                (6, 0),
                &[(0, 1)],
                &NetCostModel {
                    net_infos: &nets,
                    dist_cache: &cache,
                    network: &network,
                    cfg: &cfg,
                },
                &validity,
                &mux,
                0.5,
                stats,
            )
            .0
        };
        let sparse = probe(false);
        let exhaustive = probe(true);
        assert_eq!(sparse.argmin(), (2, 0));
        assert_eq!(sparse.topk(), exhaustive.topk());
        assert_eq!(sparse.softmin_continuous(), exhaustive.softmin_continuous());
    }

    #[test]
    fn hub_cost_prices_both_ends_of_a_two_pin_net() {
        let network = line_network();
        let mut nets = driver_net();
        nets[0].pins.truncate(2);
        nets[0].pins[1].cell_idx = Some(1);
        let hub = terminal_hub(&nets[0], GRID_W as usize);
        assert_eq!(hub, 3);
        let mut cache = DistCache::new(1, network.num_nodes());
        cache.hub_labels = true;
        for node in 0..network.num_nodes() {
            cache
                .row_mut(0)
                .insert(node as u32, node.abs_diff(hub) as f32);
        }
        let cfg = OptTransPlacerCfg::default();
        let validity = CellValidityMask::all_valid(2, GRID_W, H);
        for pin in 0..2 {
            let cost = |x| {
                evaluate_cell_at(
                    pin,
                    x,
                    0,
                    &[(0, pin)],
                    &NetCostModel {
                        net_infos: &nets,
                        dist_cache: &cache,
                        network: &network,
                        cfg: &cfg,
                    },
                    &validity,
                )
            };
            assert_eq!(cost(hub as i32), 0.0);
            assert_eq!(cost(nets[0].pins[pin].node as i32), 3.0);
        }
        nets[0].pin_src[1] = PinSource::Movable {
            idx: 1,
            off_x: 1.0,
            off_y: 0.0,
        };
        assert_eq!(
            evaluate_cell_at(
                1,
                2,
                0,
                &[(0, 1)],
                &NetCostModel {
                    net_infos: &nets,
                    dist_cache: &cache,
                    network: &network,
                    cfg: &cfg
                },
                &validity
            ),
            0.0
        );
        assert_eq!(terminal_hub(&driver_net()[0], GRID_W as usize), 6);
    }

    fn driver_cost_profile(mst_w: f64) -> Vec<f64> {
        let network = line_network();
        let net_infos = driver_net();
        let mut dist_cache = DistCache::new(1, network.num_nodes());
        // Driver-rooted labels exist but the driver's own cost never reads
        // them -- that is precisely the hole under test.
        for node in 0..network.num_nodes() {
            dist_cache.row_mut(0).insert(node as u32, node as f32);
        }
        let cfg = OptTransPlacerCfg {
            mst_edge_weight: mst_w,
            locked_pin_weight: 1.0,
            ..Default::default()
        };
        if mst_w > 0.0 {
            compute_mst_neighbors(&mut dist_cache, &net_infos, &network);
        }
        let validity = CellValidityMask::all_valid(1, GRID_W, H);
        let cell_nets = [(0usize, 0usize)];
        (0..GRID_W)
            .map(|gx| {
                evaluate_cell_at(
                    0,
                    gx,
                    0,
                    &cell_nets,
                    &NetCostModel {
                        net_infos: &net_infos,
                        dist_cache: &dist_cache,
                        network: &network,
                        cfg: &cfg,
                    },
                    &validity,
                )
            })
            .collect()
    }

    /// In driver-rooted mode `evaluate_cell_at` charges only non-driver pins, so
    /// a cell's own fanout exerts no pull: the driver's cost is identical at
    /// every legal position and the argmin is a tie-break.
    #[test]
    fn driver_rooted_cost_is_flat_without_a_tension_term() {
        let profile = driver_cost_profile(0.0);
        let first = profile[0];
        for (gx, &c) in profile.iter().enumerate() {
            assert!(
                (c - first).abs() < 1e-12,
                "driver cost at x={} is {}, expected flat {} -- hole is closed unexpectedly",
                gx,
                c,
                first
            );
        }
    }

    /// With the tension term on, the driver is pulled onto its MST
    /// neighbour. The MST over pins at x=0/6/7 is 0-6-7, so the driver's
    /// only tension edge is to the sink at x=6: cost falls monotonically up
    /// to x=6 and rises past it, a V with the minimum on the neighbour
    /// rather than a flat line with an arbitrary tie-break.
    #[test]
    fn tension_term_pulls_the_driver_onto_its_mst_neighbour() {
        let profile = driver_cost_profile(1.0);
        let argmin = profile
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .unwrap()
            .0;
        assert_eq!(
            argmin, 6,
            "driver settled at x={}, profile {:?}",
            argmin, profile
        );
        for w in profile[..=argmin].windows(2) {
            assert!(
                w[1] < w[0],
                "not decreasing up to the neighbour: {:?}",
                profile
            );
        }
        for w in profile[argmin..].windows(2) {
            assert!(
                w[1] > w[0],
                "not increasing past the neighbour: {:?}",
                profile
            );
        }
    }

    /// The pull scales with the weight -- the term is a real lever, not a
    /// tie-break nudge.
    #[test]
    fn tension_gradient_scales_with_weight() {
        let spread = |w: f64| {
            let p = driver_cost_profile(w);
            p[0] - p[(GRID_W - 1) as usize]
        };
        let s1 = spread(1.0);
        let s4 = spread(4.0);
        assert!(s1 > 0.0, "no gradient at w=1");
        assert!(
            (s4 / s1 - 4.0).abs() < 1e-9,
            "spread {} at w=4 vs {} at w=1 is not 4x",
            s4,
            s1
        );
    }
}

mod proximal_tests {
    use super::driver_hole_tests::{driver_net, line_network, GRID_W};
    use super::*;

    /// Cost of placing the (single) movable cell at each x, with the net's
    /// other pins fixed far away, for a given proximal weight.
    fn profile(prox_w: f64) -> Vec<f64> {
        let network = line_network();
        let net_infos = driver_net();
        let mut dist_cache = DistCache::new(1, network.num_nodes());
        for node in 0..network.num_nodes() {
            dist_cache.row_mut(0).insert(node as u32, node as f32);
        }
        let cfg = OptTransPlacerCfg {
            locked_pin_weight: 1.0,
            proximal_weight: prox_w,
            ..Default::default()
        };
        let validity = CellValidityMask::all_valid(1, GRID_W, 1);
        let cell_nets = [(0usize, 0usize)];
        (0..GRID_W)
            .map(|gx| {
                evaluate_cell_at(
                    0,
                    gx,
                    0,
                    &cell_nets,
                    &NetCostModel {
                        net_infos: &net_infos,
                        dist_cache: &dist_cache,
                        network: &network,
                        cfg: &cfg,
                    },
                    &validity,
                )
            })
            .collect()
    }

    /// Staying put must cost the same as with mu = 0, or mu would shift the whole
    /// surface instead of only pricing movement.
    #[test]
    fn proximal_is_zero_at_the_current_position() {
        let off = profile(0.0);
        let on = profile(2.5);
        assert!(
            (on[0] - off[0]).abs() < 1e-12,
            "staying put changed cost: {} -> {}",
            off[0],
            on[0]
        );
    }

    /// Away from the current tile the charge is exactly `mu * manhattan`.
    #[test]
    fn proximal_charges_exactly_mu_times_displacement() {
        for mu in [0.5, 2.0, 10.0] {
            let off = profile(0.0);
            let on = profile(mu);
            for gx in 0..GRID_W as usize {
                let expected = mu * gx as f64;
                let charged = on[gx] - off[gx];
                assert!(
                    (charged - expected).abs() < 1e-9,
                    "mu={} at x={}: charged {} expected {}",
                    mu,
                    gx,
                    charged,
                    expected
                );
            }
        }
    }

    /// A large enough mu pins the cell in place — the trust region has shrunk
    /// to a single tile. This is what makes it a damping knob.
    #[test]
    fn large_mu_pins_the_cell_where_it_is() {
        let p = profile(1000.0);
        let argmin = p
            .iter()
            .enumerate()
            .min_by(|a, b| a.1.partial_cmp(b.1).unwrap())
            .unwrap()
            .0;
        assert_eq!(
            argmin, 0,
            "cell moved despite a huge proximal weight: {:?}",
            p
        );
    }
}

mod memory_bound_tests {
    use super::hardening_tests::chain;
    use super::*;

    fn pin(node: usize, is_driver: bool) -> PinNode {
        PinNode {
            node,
            cell_idx: None,
            is_driver,
            is_fixed: true,
        }
    }

    fn two_pin_net(driver: usize, sink: usize) -> NetInfo {
        NetInfo {
            net_id: NetId::from_raw(0),
            debug_name: Arc::from("n"),
            pins: vec![pin(driver, true), pin(sink, false)],
            pin_src: Vec::new(),
            has_fixed_pin: true,
        }
    }

    fn line(n: usize) -> PipeNetwork {
        let mut net = chain(n, 10.0, 0.0);
        net.refresh_flat_edge_costs();
        net
    }

    /// Nodes within `r` of one pin on a line: a row may hold no more than
    /// this per pin, however far the solve itself spread.
    fn window(r: i32) -> usize {
        (2 * r + 1) as usize
    }

    /// Rows refreshed through `refresh_dist_row` must stay within the pin window
    /// even when a long net settles its whole corridor.
    #[test]
    fn refreshed_row_keeps_only_the_window_around_pins() {
        let network = line(2000);
        let info = two_pin_net(0, 1500);
        let mut ws = PathSolverWorkspace::new(network.num_nodes());
        let mut row = FxHashMap::default();
        refresh_dist_row(&mut row, &info, &network, &mut ws);

        let r = cache_radius_tiles();
        assert!(ws.settle_order.len() > 1000, "the solve spans the corridor");
        assert!(row.len() <= 2 * window(r), "{} entries kept", row.len());
        // Inside the window every label survives unchanged.
        for &node in &ws.settle_order {
            let near = (node as i32).abs() <= r || (node as i32 - 1500).abs() <= r;
            assert_eq!(
                row.get(&(node as u32)).copied(),
                near.then(|| ws.dist[node] as f32)
            );
        }
    }

    /// The Bresenham surrogate is written only within the pin window, so it must
    /// not depend on the grid.
    #[test]
    fn surrogate_field_does_not_scale_with_grid_size() {
        let info = two_pin_net(0, 150);
        let mut sizes = Vec::new();
        for n in [200, 20_000] {
            let network = line(n);
            let mut row = FxHashMap::default();
            fill_bresenham_surrogate_field(&network, 0, &info, &mut Vec::new(), &mut row);
            for (&node, &v) in &row {
                // Unloaded pipes: the field is the Manhattan distance alone.
                assert_eq!(v, node as f32);
            }
            sizes.push((row.len(), row.capacity()));
        }
        assert_eq!(sizes[0], sizes[1]);
        assert!(sizes[1].0 <= 2 * window(cache_radius_tiles()));
    }

    fn net_list(n: usize) -> Vec<NetInfo> {
        (0..n).map(|i| two_pin_net(i, i + 1)).collect()
    }

    /// Deterministic stand-in for a net solve: a few pairs on a handful of
    /// shared pipes, with flows whose sums depend on association order.
    fn fake_solve(net_idx: usize, flows: &mut Vec<(u32, f64)>) -> f64 {
        let mut h = net_idx as u64 ^ 0x9e37_79b9_7f4a_7c15;
        for _ in 0..(1 + net_idx % 5) {
            h = h
                .wrapping_mul(0x5851_f42d_4c95_7f2d)
                .wrapping_add(1442695040888963407);
            flows.push(((h >> 59) as u32, 1.0 / (3.0 + (h >> 40) as f64 % 97.0)));
        }
        (h >> 11) as f64 / (1u64 << 53) as f64 / 7.0
    }

    /// Usage and energy must not depend on how many threads solved the nets:
    /// usage is the net-order sum, energy the `batch_size`-grouped sum.
    #[test]
    fn windowed_solve_is_independent_of_thread_count() {
        let nets = net_list(5_000);
        let batch_size = 37;
        let mut want_usage = vec![0.0f64; 32];
        let (mut want_energy, mut group) = (0.0f64, 0.0f64);
        for i in 0..nets.len() {
            let mut flows = Vec::new();
            group += fake_solve(i, &mut flows);
            for (pipe, flow) in flows {
                want_usage[pipe as usize] += flow;
            }
            if (i + 1) % batch_size == 0 || i + 1 == nets.len() {
                want_energy += group;
                group = 0.0;
            }
        }

        for threads in [1, 3, 8] {
            let pool = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap();
            let mut usage = vec![0.0f64; 32];
            let mut slots = vec![(); nets.len()];
            let (stats, energy) = solve_windowed(
                &nets,
                &mut slots,
                batch_size,
                &pool,
                &mut usage,
                || (),
                |_, net_idx, _, _, solved: &mut usize, flows| {
                    *solved += 1;
                    fake_solve(net_idx, flows)
                },
            );
            assert_eq!(stats.iter().sum::<usize>(), nets.len());
            let bits = |v: &[f64]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
            assert_eq!(bits(&usage), bits(&want_usage), "{threads} threads");
            assert_eq!(energy.to_bits(), want_energy.to_bits(), "{threads} threads");
        }
    }
}

mod energy_decomposition_tests {
    use super::driver_hole_tests::line_network;
    use super::*;
    use crate::placer::opt_trans::resistance::ResistanceModel;
    use crate::placer::opt_trans::tile_cache::SpanCostTable;
    use rstest::rstest;

    #[rstest]
    #[case::static_cost_only(3.0, 1.0, 0.0, 0.0)]
    #[case::uncongested(0.0, 1.0, 0.0, 0.0)]
    #[case::history_only(0.0, 1.0, 2.0, 2.0 / 3.0)]
    #[case::static_and_history(3.0, 1.0, 2.0, 2.0 / 6.0)]
    fn congestion_share_excludes_static_switch_matrix_cost(
        #[case] static_cost: f64,
        #[case] net_count: f64,
        #[case] history: f64,
        #[case] want_share: f64,
    ) {
        let mut network = line_network();
        let n_pipes = network.pipes.len();
        for pipe in &mut network.pipes {
            pipe.net_count = net_count;
            pipe.capacity = 1.0e6;
        }
        network.pipe_history = vec![history; n_pipes];
        let free_flow = 1.0 + static_cost;
        network.span_cost_table = SpanCostTable {
            enabled: true,
            pipe_entry: vec![0; n_pipes],
            costs: vec![free_flow],
            costs_int: vec![(free_flow * 100.0) as u32],
            static_costs: vec![static_cost],
            ..SpanCostTable::disabled()
        };
        let d = energy_decomposition(&network, &ResistanceModel);
        let total_nets = net_count * n_pipes as f64;
        assert!(
            (d.static_cost - static_cost * total_nets).abs() < 1e-6,
            "{d:?}"
        );
        assert!((d.congestion_share() - want_share).abs() < 1e-6, "{d:?}");
    }
}
