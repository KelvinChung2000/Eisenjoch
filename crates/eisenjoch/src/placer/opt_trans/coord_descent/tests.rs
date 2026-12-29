//! Unit tests for the DCD loop and its solves.

use std::sync::Arc;

use rstest::rstest;

use super::bresenham::fill_surrogate_field;
use super::dist_cache::DistRow;
use super::evaluate::NetCostModel;
use super::fullscan::{probe_grid, SoftminAccumulator};
use super::net_info::Pin;
use super::report::EnergyDecomposition;
use super::solve::{refresh_dist_row, solve_windowed, update_pipe_history, ChunkOut};
use super::*;
use crate::placer::opt_trans::network::{cost_to_int, Tile};
use crate::placer::opt_trans::path_solver::PathSolverWorkspace;
use crate::placer::opt_trans::positions::PinSource;
use crate::placer::opt_trans::resistance::ResistanceModel;
use crate::placer::opt_trans::tile_cache::SpanCostTable;

const LINE_WIDTH: i32 = 8;

fn line(n_nodes: usize) -> PipeNetwork {
    PipeNetwork::uniform_grid(n_nodes as i32, 1, 1.0)
}

fn movable_pin(node: usize, cell: usize, offset: (f64, f64)) -> Pin {
    Pin {
        node,
        source: PinSource::Movable { cell, offset },
        is_fixed: false,
    }
}

fn fixed_pin(node: usize) -> Pin {
    Pin {
        node,
        source: PinSource::Fixed {
            x: node as f64,
            y: 0.0,
        },
        is_fixed: true,
    }
}

fn net_of(pins: Vec<Pin>) -> NetInfo {
    NetInfo {
        name: Arc::from("n"),
        has_fixed_pin: pins.iter().any(|pin| pin.is_fixed),
        pins,
        path_weight: 1.0,
    }
}

/// Cell 0 drives from x=0; two fixed sinks sit at x=6 and x=7.
fn driver_net() -> NetInfo {
    net_of(vec![
        movable_pin(0, 0, (0.0, 0.0)),
        fixed_pin(6),
        fixed_pin(7),
    ])
}

/// One net on the line, with the labels and weights that price its cells.
struct LineFixture {
    network: PipeNetwork,
    net_infos: Vec<NetInfo>,
    cell_nets: CellNets,
    dist_cache: DistCache,
    pulls: PullTerms,
    cfg: OptTransPlacerCfg,
    validity: CellValidityMask,
}

impl LineFixture {
    fn new(
        net: NetInfo,
        hub_labels: bool,
        labels: impl IntoIterator<Item = (u32, f32)>,
        cfg: OptTransPlacerCfg,
    ) -> Self {
        let network = line(LINE_WIDTH as usize);
        let net_infos = vec![net];
        let mut dist_cache = DistCache::new(1, hub_labels);
        dist_cache.rows[0].extend(labels);
        let mut pulls = PullTerms::new(network.num_nodes());
        pulls.update_nets(&net_infos, &network, &cfg);
        Self {
            cell_nets: nets_by_cell(&net_infos, 2),
            validity: CellValidityMask::all_valid(2, LINE_WIDTH, 1),
            network,
            net_infos,
            dist_cache,
            pulls,
            cfg,
        }
    }

    fn model(&self) -> NetCostModel<'_> {
        NetCostModel {
            net_infos: &self.net_infos,
            cell_nets: &self.cell_nets,
            dist_cache: &self.dist_cache,
            pulls: &self.pulls,
            network: &self.network,
            cfg: &self.cfg,
            validity: &self.validity,
        }
    }

    fn cost_profile(&self, cell: usize) -> Vec<f64> {
        let model = self.model();
        (0..LINE_WIDTH).map(|x| model.cost(cell, (x, 0))).collect()
    }
}

fn argmin(profile: &[f64]) -> usize {
    (0..profile.len())
        .min_by(|&a, &b| profile[a].total_cmp(&profile[b]))
        .expect("the profile is not empty")
}

mod softmin {
    use super::*;

    const START: Tile = (4, 6);

    #[rstest]
    #[case::argmin_at_large_theta(
        1000.0, &[((5, 5), 10.0), ((10, 10), 1.0), ((0, 0), 5.0)], (10.0, 10.0), (10, 10), 1e-6)]
    #[case::midpoint_of_a_symmetric_pair(
        0.1, &[((0, 0), 3.0), ((10, 10), 3.0)], (5.0, 5.0), (0, 0), 1e-9)]
    #[case::infinite_costs_are_ignored(
        0.5, &[((0, 0), f64::INFINITY), ((7, 3), 2.0), ((9, 9), f64::INFINITY)], (7.0, 3.0), (7, 3), 1e-9)]
    #[case::start_when_nothing_is_finite(
        0.5, &[((1, 1), f64::INFINITY)], (4.0, 6.0), START, 1e-9)]
    fn lands_on(
        #[case] theta: f64,
        #[case] probes: &[(Tile, f64)],
        #[case] want: (f64, f64),
        #[case] want_argmin: Tile,
        #[case] tolerance: f64,
    ) {
        let mut ranking = SoftminAccumulator::new(theta, START);
        for &(tile, cost) in probes {
            ranking.observe(tile, cost);
        }
        let (x, y) = ranking.softmin();
        assert!((x - want.0).abs() < tolerance, "x={x}");
        assert!((y - want.1).abs() < tolerance, "y={y}");
        assert_eq!(ranking.argmin(), want_argmin);
    }

    /// The rescale on a new lowest cost must keep the mean equal to a two-pass
    /// log-sum-exp.
    #[test]
    fn descending_costs_match_the_two_pass_softmin() {
        let probes = [
            ((0, 0), 20.0),
            ((10, 0), 5.0),
            ((10, 10), 2.0),
            ((0, 10), 2.0),
        ];
        let theta = 0.3;
        let lowest = 2.0;
        let mut ranking = SoftminAccumulator::new(theta, START);
        let (mut weight, mut weighted_x, mut weighted_y) = (0.0, 0.0, 0.0);
        for (tile, cost) in probes {
            ranking.observe(tile, cost);
            let w = (-theta * (cost - lowest)).exp();
            weight += w;
            weighted_x += w * f64::from(tile.0);
            weighted_y += w * f64::from(tile.1);
        }
        let (x, y) = ranking.softmin();
        assert!((x - weighted_x / weight).abs() < 1e-9, "x={x}");
        assert!((y - weighted_y / weight).abs() < 1e-9, "y={y}");
    }

    #[test]
    fn sparse_probe_matches_exhaustive_probe_with_tied_costs() {
        let mut net = driver_net();
        net.pins[1] = movable_pin(6, 1, (0.0, 0.0));
        let labels = [(6, 1.0), (2, 1.0)];
        let fixture = LineFixture::new(net, false, labels, OptTransPlacerCfg::default());
        let model = fixture.model();
        let ctx = Context::new(crate::chipdb::testutil::make_test_chipdb());
        let mux_tracker = MuxSlotTracker::build(&ctx, &[]);

        let sparse = probe_grid(&model, &mux_tracker, 1, (6, 0), 0.5);
        let mut exhaustive = SoftminAccumulator::new(0.5, (6, 0));
        for x in 0..LINE_WIDTH {
            exhaustive.observe((x, 0), model.cost(1, (x, 0)));
        }
        assert_eq!(sparse.argmin(), (2, 0));
        assert_eq!(sparse.ranked(), exhaustive.ranked());
        assert_eq!(sparse.softmin(), exhaustive.softmin());
    }
}

mod hardening {
    use super::*;

    /// The capacity is 10, and a span-1 pipe may borrow a quarter more.
    #[rstest]
    #[case::idle(0.0, 0.1, false)]
    #[case::at_capacity(10.0, 0.1, false)]
    #[case::at_effective_capacity(12.5, 0.1, false)]
    #[case::above_effective_capacity(12.6, 0.1, true)]
    #[case::far_above(25.0, 0.1, true)]
    #[case::zero_step_is_off(100.0, 0.0, false)]
    fn history_grows_only_above_effective_capacity(
        #[case] usage: f64,
        #[case] step: f64,
        #[case] grows: bool,
    ) {
        let mut network = line(2);
        update_pipe_history(&mut network, &[usage], step);
        assert_eq!(network.pipe_history[0] > 0.0, grows);
        network.reset();
        assert_eq!(network.pipe_history[0], 0.0);
    }

    #[test]
    fn history_never_decays() {
        let mut network = line(2);
        let histories: Vec<f64> = [25.0, 0.0, 0.0, 25.0, 0.0, 0.0, 0.0]
            .into_iter()
            .map(|usage| {
                update_pipe_history(&mut network, &[usage], 0.1);
                network.pipe_history[0]
            })
            .collect();
        assert!(histories.is_sorted(), "{histories:?}");
        assert!(histories[0] > 0.0);
        assert!(histories.last() > histories.first(), "{histories:?}");
    }

    #[rstest]
    #[case::low_usage_first(0.6, 1.4)]
    #[case::high_usage_first(1.4, 0.6)]
    fn span_cost_entry_ignores_pipe_order(#[case] first: f64, #[case] second: f64) {
        let resistance = ResistanceModel::default();
        let mut network = line(3);
        for (pipe, usage) in network.pipes.iter_mut().zip([first, second]) {
            pipe.capacity = 1.0;
            pipe.net_count = usage;
        }
        let table = SpanCostTable::build(&network, &resistance);
        assert_eq!(table.pipe_entry[0], table.pipe_entry[1]);
        network.span_costs = Some(table);

        network.pipes[0].net_count = 1.0;
        let want = resistance.effective_resistance(&network.pipes[0]);
        let cost = network.pipe_cost(0);
        assert!((cost - want).abs() < 1e-12, "{cost} vs {want}");
    }

    /// Pipes with the same key share a table entry, so the history must survive
    /// as a per-pipe addend, also on the packed edges the solver reads.
    #[rstest]
    fn history_survives_span_cost_sharing(#[values(false, true)] with_table: bool) {
        let mut network = line(3);
        for pipe in &mut network.pipes {
            pipe.net_count = 4.0;
        }
        network.pipe_history = vec![0.7, 0.0];
        if with_table {
            let table = SpanCostTable::build(&network, &ResistanceModel::default());
            assert_eq!(table.pipe_entry[0], table.pipe_entry[1]);
            network.span_costs = Some(table);
        }
        network.refresh_flat_edge_costs();

        let gap = network.pipe_cost(0) - network.pipe_cost(1);
        assert!((gap - 0.7).abs() < 1e-9, "gap={gap}");

        let edges = &network.flat_adjacency;
        let packed_cost = |pipe: u32| {
            let edge = edges.pipe_idx.iter().position(|&p| p == pipe);
            edges.cost_int[edge.expect("the pipe has an edge")]
        };
        assert_eq!(packed_cost(0) - packed_cost(1), cost_to_int(0.7));
    }
}

mod cost_model {
    use super::*;

    #[test]
    fn hub_labels_price_both_ends_of_a_two_pin_net() {
        let hub = 3;
        let ends = |sink_offset: (f64, f64)| {
            net_of(vec![
                movable_pin(0, 0, (0.0, 0.0)),
                movable_pin(6, 1, sink_offset),
            ])
        };
        let labels = || (0..LINE_WIDTH as u32).map(|node| (node, node.abs_diff(hub as u32) as f32));
        let fixture = LineFixture::new(
            ends((0.0, 0.0)),
            true,
            labels(),
            OptTransPlacerCfg::default(),
        );
        assert_eq!(fixture.net_infos[0].terminal_hub(&fixture.network), hub);
        assert_eq!(driver_net().terminal_hub(&fixture.network), 6);
        for (cell, node) in [(0, 0), (1, 6)] {
            assert_eq!(fixture.model().cost(cell, (hub as i32, 0)), 0.0);
            assert_eq!(fixture.model().cost(cell, (node, 0)), 3.0);
        }

        let clustered = LineFixture::new(
            ends((1.0, 0.0)),
            true,
            labels(),
            OptTransPlacerCfg::default(),
        );
        assert_eq!(clustered.model().cost(1, (hub as i32 - 1, 0)), 0.0);
    }

    fn driver_cost_profile(mst_edge_weight: f64, proximal_weight: f64) -> Vec<f64> {
        let cfg = OptTransPlacerCfg {
            mst_edge_weight,
            proximal_weight,
            ..OptTransPlacerCfg::default()
        };
        let labels = (0..LINE_WIDTH as u32).map(|node| (node, node as f32));
        LineFixture::new(driver_net(), false, labels, cfg).cost_profile(0)
    }

    /// Driver-rooted labels charge only the sinks, so a driver feels no pull from
    /// its own fanout.
    #[test]
    fn driver_rooted_cost_is_flat_without_a_tension_term() {
        let profile = driver_cost_profile(0.0, 0.0);
        assert!(
            profile
                .iter()
                .all(|&cost| (cost - profile[0]).abs() < 1e-12),
            "{profile:?}"
        );
    }

    /// The MST over pins at x = 0, 6 and 7 joins the driver to x = 6 only, so
    /// the cost is a V with its minimum there.
    #[test]
    fn tension_term_pulls_the_driver_onto_its_mst_neighbour() {
        let profile = driver_cost_profile(1.0, 0.0);
        assert_eq!(argmin(&profile), 6, "{profile:?}");
        assert!(profile[..=6].windows(2).all(|w| w[1] < w[0]), "{profile:?}");
        assert!(profile[6..].windows(2).all(|w| w[1] > w[0]), "{profile:?}");
    }

    #[test]
    fn tension_gradient_scales_with_weight() {
        let spread = |weight: f64| {
            let profile = driver_cost_profile(weight, 0.0);
            profile[0] - profile[LINE_WIDTH as usize - 1]
        };
        assert!(spread(1.0) > 0.0);
        assert!((spread(4.0) / spread(1.0) - 4.0).abs() < 1e-9);
    }

    /// The charge is zero at the current tile, or it would shift the whole
    /// surface, and a large weight holds the cell there.
    #[rstest]
    fn proximal_charges_exactly_its_weight_times_displacement(
        #[values(0.5, 2.0, 2.5, 10.0, 1000.0)] weight: f64,
    ) {
        let without = driver_cost_profile(0.0, 0.0);
        let with = driver_cost_profile(0.0, weight);
        for (x, (with, without)) in with.iter().zip(&without).enumerate() {
            let charged = with - without;
            assert!(
                (charged - weight * x as f64).abs() < 1e-9,
                "x={x}: {charged}"
            );
        }
        assert_eq!(argmin(&with), 0, "{with:?}");
    }
}

mod memory_bounds {
    use super::*;

    fn two_pin_net(driver: usize, sink: usize) -> NetInfo {
        net_of(vec![fixed_pin(driver), fixed_pin(sink)])
    }

    /// Nodes of a line within the cache radius of either pin.
    fn two_windows(cfg: &OptTransPlacerCfg) -> usize {
        2 * (2 * cfg.cache_radius + 1) as usize
    }

    #[test]
    fn refreshed_row_keeps_only_the_window_around_pins() {
        let cfg = OptTransPlacerCfg::default();
        let mut network = line(2000);
        network.refresh_flat_edge_costs();
        let mut ws = PathSolverWorkspace::new(network.num_nodes());
        let mut row = DistRow::default();
        refresh_dist_row(&mut row, &two_pin_net(0, 1500), &network, &cfg, &mut ws);

        assert!(ws.settle_order.len() > 1000, "the solve spans the corridor");
        assert!(row.len() <= two_windows(&cfg), "{} entries kept", row.len());
        for &node in &ws.settle_order {
            let is_near = node.min(node.abs_diff(1500)) <= cfg.cache_radius as usize;
            let want = is_near.then(|| ws.dist[node] as f32);
            assert_eq!(row.get(&(node as u32)).copied(), want);
        }
    }

    #[test]
    fn surrogate_field_does_not_scale_with_grid_size() {
        let cfg = OptTransPlacerCfg::default();
        let sizes = [200, 20_000].map(|n_nodes| {
            let mut network = line(n_nodes);
            network.refresh_flat_edge_costs();
            let mut row = DistRow::default();
            fill_surrogate_field(&mut row, &two_pin_net(0, 150), &network, &cfg);
            for (&node, &label) in &row {
                assert_eq!(
                    label, node as f32,
                    "unloaded pipes leave the Manhattan distance"
                );
            }
            (row.len(), row.capacity())
        });
        assert_eq!(sizes[0], sizes[1]);
        assert!(sizes[1].0 <= two_windows(&cfg));
    }

    /// Stands in for a net solve: a few pairs on shared pipes, with flows whose
    /// sums depend on association order.
    fn fake_solve(net: usize, flows: &mut Vec<(u32, f64)>) -> f64 {
        let mut hash = net as u64 ^ 0x9e37_79b9_7f4a_7c15;
        for _ in 0..=(net % 5) {
            hash = hash
                .wrapping_mul(0x5851_f42d_4c95_7f2d)
                .wrapping_add(0x1405_7b7e_f767_814f);
            flows.push((
                (hash >> 59) as u32,
                1.0 / (3.0 + (hash >> 40) as f64 % 97.0),
            ));
        }
        (hash >> 11) as f64 / (1u64 << 53) as f64 / 7.0
    }

    /// Usage must equal the net-order sum and energy the batch-grouped sum.
    #[rstest]
    fn windowed_solve_is_independent_of_thread_count(#[values(1, 3, 8)] threads: usize) {
        let network = line(33);
        let nets: Vec<NetInfo> = (0..5_000).map(|i| two_pin_net(i, i + 1)).collect();
        let cfg = OptTransPlacerCfg {
            net_parallel_batch_size: 700,
            ..OptTransPlacerCfg::default()
        };
        let mut want_usage = vec![0.0f64; network.pipes.len()];
        let mut want_energy = 0.0;
        let mut flows = Vec::new();
        let net_indices: Vec<usize> = (0..nets.len()).collect();
        for batch in net_indices.chunks(cfg.net_parallel_batch_size) {
            let mut energy = 0.0;
            for &net in batch {
                energy += fake_solve(net, &mut flows);
            }
            want_energy += energy;
        }
        for (pipe, flow) in flows {
            want_usage[pipe as usize] += flow;
        }

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .expect("the test pool starts");
        let inputs = SolveInputs {
            network: &network,
            net_infos: &nets,
            cfg: &cfg,
            solve_pool: &pool,
            ws_pool: &WorkspacePool::new(1),
            displacement: None,
        };
        let mut solves = vec![0; nets.len()];
        let outcome = solve_windowed(
            &inputs,
            &mut solves,
            SolvePass::Usage,
            || (),
            |(), info, solves: &mut i32, chunk: &mut ChunkOut| {
                *solves += 1;
                fake_solve(info.driver_node(), &mut chunk.flows)
            },
        );
        let bits = |values: &[f64]| values.iter().map(|v| v.to_bits()).collect::<Vec<_>>();
        assert!(solves.iter().all(|&count| count == 1));
        assert_eq!(bits(&outcome.edge_usage), bits(&want_usage));
        assert_eq!(bits(&[outcome.energy]), bits(&[want_energy]));
    }
}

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
    let mut network = line(LINE_WIDTH as usize);
    let n_pipes = network.pipes.len();
    for pipe in &mut network.pipes {
        pipe.net_count = net_count;
        pipe.capacity = 1.0e6;
    }
    network.pipe_history = vec![history; n_pipes];
    let free_flow = 1.0 + static_cost;
    network.span_costs = Some(SpanCostTable {
        pipe_entry: vec![0; n_pipes],
        costs: vec![free_flow],
        costs_int: vec![cost_to_int(free_flow)],
        static_costs: vec![static_cost],
    });
    let energy = EnergyDecomposition::of(&network, &ResistanceModel::default());
    let total_nets = net_count * n_pipes as f64;
    assert!((energy.static_cost - static_cost * total_nets).abs() < 1e-6);
    assert!((energy.congestion_share() - want_share).abs() < 1e-6);
}
