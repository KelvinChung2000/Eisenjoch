use rstest::rstest;

use super::*;

struct Solved {
    result: DialLogitResult,
    ws: PathSolverWorkspace,
    usage: Vec<f64>,
}

/// Nodes in a line from node 0, joined by `edges`.
fn solve(
    n_nodes: i32,
    edges: &[(usize, usize, f64)],
    sinks: &[(usize, f64)],
    union_usage: bool,
) -> Solved {
    let network = PipeNetwork::from_edges(n_nodes, 1, edges);
    let cfg = PathSolverCfg {
        union_usage,
        ..PathSolverCfg::default()
    };
    let mut ws = PathSolverWorkspace::new(network.num_nodes());
    let solver = NetSolver {
        network: &network,
        cfg: &cfg,
        displacement: None,
        collect_usage: true,
    };
    let result = solver.solve(0, sinks, &mut ws);
    let mut usage = vec![0.0; network.pipes.len()];
    for &(pipe, flow) in ws.edge_flows() {
        usage[pipe as usize] += flow;
    }
    Solved { result, ws, usage }
}

fn assert_close(got: &[f64], expected: &[f64]) {
    assert_eq!(got.len(), expected.len());
    for (pipe, (got, expected)) in got.iter().zip(expected).enumerate() {
        assert!(
            (got - expected).abs() < 1e-9,
            "pipe {pipe}: {got} != {expected}"
        );
    }
}

const Y_TRUNK_THEN_TWO_BRANCHES: [(usize, usize, f64); 3] = [(0, 1, 1.0), (1, 2, 1.0), (1, 3, 1.0)];
const TWO_PIPE_CHAIN: [(usize, usize, f64); 2] = [(0, 1, 1.0), (1, 2, 1.0)];

/// Conserved flow under-counts each branch of a broadcast by the fanout. The
/// union books what the router consumes: one wire per tree edge, whatever the
/// injected demand and however many sinks share the trunk.
#[rstest]
#[case::flow_splits_over_branches(&Y_TRUNK_THEN_TWO_BRANCHES, &[(2, 0.5), (3, 0.5)], false, &[1.0, 0.5, 0.5])]
#[case::union_counts_every_edge_once(&Y_TRUNK_THEN_TWO_BRANCHES, &[(2, 0.5), (3, 0.5)], true, &[1.0; 3])]
#[case::union_ignores_unit_demand(&Y_TRUNK_THEN_TWO_BRANCHES, &[(2, 1.0), (3, 1.0)], true, &[1.0; 3])]
#[case::union_ignores_large_demand(&Y_TRUNK_THEN_TWO_BRANCHES, &[(2, 7.0), (3, 7.0)], true, &[1.0; 3])]
#[case::flow_at_fanout_one(&TWO_PIPE_CHAIN, &[(2, 1.0)], false, &[1.0; 2])]
#[case::union_at_fanout_one(&TWO_PIPE_CHAIN, &[(2, 1.0)], true, &[1.0; 2])]
fn usage_model_books_pipes(
    #[case] edges: &[(usize, usize, f64)],
    #[case] sinks: &[(usize, f64)],
    #[case] union_usage: bool,
    #[case] expected: &[f64],
) {
    let solved = solve(4, edges, sinks, union_usage);
    assert_close(&solved.usage, expected);
}

#[test]
fn dial_single_path_loads_all_demand() {
    let solved = solve(3, &TWO_PIPE_CHAIN, &[(2, 1.0)], false);
    assert_eq!(solved.result.missing_demand, 0.0);
    assert_close(&solved.usage, &[1.0, 1.0]);
    assert!((solved.ws.dist[2] - 2.0).abs() < 1e-12);
}

#[test]
fn dial_equal_cost_diamond_splits_evenly() {
    let diamond = [(0, 1, 1.0), (1, 3, 1.0), (0, 2, 1.0), (2, 3, 1.0)];
    let solved = solve(4, &diamond, &[(3, 1.0)], false);
    assert_eq!(solved.result.missing_demand, 0.0);
    assert_close(&solved.usage, &[0.5; 4]);
    assert!((solved.ws.dist[3] - 2.0).abs() < 1e-12);
    assert!((solved.result.energy - 2.0).abs() < 1e-12);
}

#[test]
fn dial_unequal_cost_diamond_prefers_cheaper_branch() {
    let diamond = [(0, 1, 1.0), (1, 3, 1.0), (0, 2, 1.0), (2, 3, 2.0)];
    let Solved { result, usage, .. } = solve(4, &diamond, &[(3, 1.0)], false);
    assert_eq!(result.missing_demand, 0.0);
    assert!(usage[0] > usage[2]);
    assert!(usage[1] > usage[3]);
    assert!((usage[1] + usage[3] - 1.0).abs() < 1e-12);
}

#[test]
fn dial_reports_unreachable_sink_demand() {
    let solved = solve(3, &[(0, 1, 1.0)], &[(2, 1.5)], false);
    assert_eq!(solved.result.missing_demand, 1.5);
    assert_eq!(solved.usage, [0.0]);
}

/// A workspace is pooled per thread, so anything it sizes by the pipe
/// count is paid `threads` times over. Solving the same net on a network
/// with 20 000 more pipes elsewhere must leave it exactly as large.
#[test]
fn workspace_does_not_scale_with_pipe_count() {
    let chain = [(0, 1, 1.0), (1, 2, 1.0), (2, 3, 1.0)];
    let mut crowded = chain.to_vec();
    crowded.extend(std::iter::repeat_n((4, 5, 1.0), 20_000));
    let small = solve(6, &chain, &[(3, 1.0)], false);
    let large = solve(6, &crowded, &[(3, 1.0)], false);
    assert_close(&large.usage[..3], &[1.0; 3]);
    assert_eq!(small.ws.heap_bytes(), large.ws.heap_bytes());
}
