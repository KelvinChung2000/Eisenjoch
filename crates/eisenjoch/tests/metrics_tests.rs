mod common;

use common::{add_cell, add_net, drive, make_context, make_context_with_cells, sink};
use eisenjoch::chipdb::BelId;
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::metrics::{
    add_edge_crossings, bresenham_line, compute_bbox, compute_net_demand,
    compute_sliding_window_density, congestion_report, estimate_congestion, net_hpwl,
    net_line_estimate, placement_density, total_hpwl, Axis, BoundingBox, EdgeGrids,
};
use eisenjoch::netlist::NetId;
use rstest::rstest;

/// Bind `cell_i` to the one BEL of tile `tiles[i]`. The synthetic grid is 2x2, and
/// tile `t` is at `(t % 2, t / 2)`.
fn placed_on(tiles: &[i32]) -> (Context, NetId) {
    let mut ctx = make_context_with_cells(tiles.len());
    for (index, &tile) in tiles.iter().enumerate() {
        let name = ctx.id(&format!("cell_{index}"));
        let cell = ctx.design.cell_by_name(name).expect("a cell of the design");
        assert!(ctx.bind_bel(BelId::new(tile, 0), cell, PlaceStrength::Placer));
    }
    let net = ctx.design.net_by_name(ctx.id("net_0")).expect("net_0");
    (ctx, net)
}

#[rstest]
#[case::horizontal((0, 0), (3, 0), &[(0, 0), (1, 0), (2, 0), (3, 0)])]
#[case::vertical((0, 0), (0, 3), &[(0, 0), (0, 1), (0, 2), (0, 3)])]
#[case::diagonal((0, 0), (3, 3), &[(0, 0), (1, 1), (2, 2), (3, 3)])]
#[case::single_point((2, 3), (2, 3), &[(2, 3)])]
fn bresenham_points(
    #[case] from: (i32, i32),
    #[case] to: (i32, i32),
    #[case] points: &[(i32, i32)],
) {
    assert_eq!(bresenham_line(from.0, from.1, to.0, to.1), points);
}

#[rstest]
fn bresenham_steps_along_the_longer_axis(
    #[values(
        (0, 0, 3, 0), (0, 0, 0, 3), (0, 0, 3, 3), (0, 0, 1, 3), (2, 3, 2, 3), (3, 3, 0, 0),
        (0, 0, 5, 0), (0, 0, -5, 0), (0, 0, 0, 5), (0, 0, 0, -5), (0, 0, 5, 5), (0, 0, -5, -5),
        (0, 0, 5, 3), (0, 0, 3, 5), (0, 0, -5, 3), (0, 0, 3, -5),
        (0, 0, 7, 3), (0, 0, 3, 7), (5, 5, -2, -3), (0, 0, 10, 1)
    )]
    (x0, y0, x1, y1): (i32, i32, i32, i32),
) {
    let (dx, dy) = ((x1 - x0).abs(), (y1 - y0).abs());
    let points = bresenham_line(x0, y0, x1, y1);
    assert_eq!(points.len(), dx.max(dy) as usize + 1);
    assert_eq!(points.first(), Some(&(x0, y0)));
    assert_eq!(points.last(), Some(&(x1, y1)));
    for step in points.windows(2) {
        let x_step = (step[1].0 - step[0].0).abs();
        let y_step = (step[1].1 - step[0].1).abs();
        let (major, minor) = if dx >= dy {
            (x_step, y_step)
        } else {
            (y_step, x_step)
        };
        assert_eq!(major, 1);
        assert!(minor <= 1);
    }
}

#[test]
fn bresenham_reversed_line_has_the_same_points() {
    let mut backward = bresenham_line(7, 3, 0, 0);
    backward.reverse();
    assert_eq!(bresenham_line(0, 0, 7, 3), backward);
}

#[test]
fn congestion_no_nets() {
    assert_eq!(
        estimate_congestion(&make_context(), 0.5).max_congestion,
        0.0
    );
}

#[test]
fn horizontal_nets_in_two_rows_load_only_their_own_east_edges() {
    let mut ctx = make_context();
    let mut cells = Vec::new();
    for row in 0..2 {
        let driver = add_cell(&mut ctx, &format!("driver_{row}"), "LUT6");
        let user = add_cell(&mut ctx, &format!("user_{row}"), "LUT6");
        let net = add_net(&mut ctx, &format!("net_{row}"));
        drive(&mut ctx, net, driver, "Q");
        sink(&mut ctx, net, user, "A");
        cells.extend([driver, user]);
    }
    for (tile, cell) in (0..).zip(cells) {
        assert!(ctx.bind_bel(BelId::new(tile, 0), cell, PlaceStrength::Placer));
    }

    let (east, south) = compute_net_demand(&ctx);

    assert_eq!(east, [[1.0, 0.0], [1.0, 0.0]]);
    assert_eq!(south, [[0.0, 0.0], [0.0, 0.0]]);
    assert!(estimate_congestion(&ctx, 0.0).max_congestion > 0.0);
}

#[test]
fn density_of_a_placement() {
    assert_eq!(placement_density(&make_context(), 1).max_density, 0.0);
    let (ctx, _) = placed_on(&[0, 1]);
    assert!(placement_density(&ctx, 1).max_density > 0.0);
}

#[rstest]
#[case(1, 2, true)]
#[case(5, 7, true)]
#[case(3, 4, true)]
#[case(0, 2, false)]
#[case(1, 1, false)]
#[case(6, 4, false)]
#[case(3, 8, false)]
fn bbox_contains(#[case] x: i32, #[case] y: i32, #[case] inside: bool) {
    let bbox = BoundingBox {
        x0: 1,
        y0: 2,
        x1: 5,
        y1: 7,
    };
    assert_eq!(bbox.contains(x, y), inside);
}

#[test]
fn bbox_surrounds_the_placed_cells() {
    let (ctx, net) = placed_on(&[0, 3]);
    assert_eq!(
        compute_bbox(&ctx, net, 0),
        BoundingBox {
            x0: 0,
            y0: 0,
            x1: 1,
            y1: 1
        }
    );
}

#[test]
fn hpwl_unplaced_is_zero() {
    let ctx = make_context_with_cells(2);
    let net = ctx.design.net_by_name(ctx.id("net_0")).expect("net_0");
    assert_eq!(net_hpwl(&ctx, net), 0.0);
}

#[rstest]
#[case::neighbours(&[0, 1], 1.0, 1.0)]
#[case::opposite_corners(&[0, 3], 2.0, 1.0)]
#[case::shared_edge_counts_once(&[0, 1, 3], 2.0, 2.0)]
fn wirelength_of_a_placed_net(
    #[case] tiles: &[i32],
    #[case] hpwl: f64,
    #[case] line_estimate: f64,
) {
    let (ctx, net) = placed_on(tiles);
    assert_eq!(net_hpwl(&ctx, net), hpwl);
    assert_eq!(total_hpwl(&ctx), hpwl);
    assert_eq!(net_line_estimate(&ctx, net), line_estimate);
}

fn grids(width: usize, height: usize, value: f64) -> EdgeGrids {
    let grid = vec![vec![value; width]; height];
    (grid.clone(), grid)
}

#[rstest]
#[case::eastward((3, 1), &[(0, 0, 2, 0)], &[(0, 0, 1.0), (1, 0, 1.0)], &[])]
#[case::westward((3, 1), &[(2, 0, 0, 0)], &[(0, 0, 1.0), (1, 0, 1.0)], &[])]
#[case::southward((1, 3), &[(0, 0, 0, 2)], &[], &[(0, 0, 1.0), (0, 1, 1.0)])]
#[case::diagonal(
    (3, 3), &[(0, 0, 2, 2)], &[(0, 0, 1.0), (1, 1, 1.0)], &[(0, 0, 1.0), (1, 1, 1.0)]
)]
#[case::same_point((3, 3), &[(1, 1, 1, 1)], &[], &[])]
#[case::two_nets((3, 1), &[(0, 0, 2, 0), (0, 0, 2, 0)], &[(0, 0, 2.0), (1, 0, 2.0)], &[])]
#[case::perpendicular(
    (3, 3),
    &[(0, 1, 2, 1), (1, 0, 1, 2)],
    &[(0, 1, 1.0), (1, 1, 1.0)],
    &[(1, 0, 1.0), (1, 1, 1.0)]
)]
fn edge_crossings_of_lines(
    #[case] (width, height): (usize, usize),
    #[case] lines: &[(i32, i32, i32, i32)],
    #[case] east: &[(usize, usize, f64)],
    #[case] south: &[(usize, usize, f64)],
) {
    let mut demand = grids(width, height, 0.0);
    for &(x0, y0, x1, y1) in lines {
        add_edge_crossings(&bresenham_line(x0, y0, x1, y1), &mut demand);
    }
    let mut expected = grids(width, height, 0.0);
    for &(x, y, count) in east {
        expected.0[y][x] = count;
    }
    for &(x, y, count) in south {
        expected.1[y][x] = count;
    }
    assert_eq!(demand, expected);
}

#[rstest]
#[case::zero(0.0, 0.0)]
#[case::uniform(2.0, 0.5)]
fn congestion_of_uniform_demand(#[case] demand: f64, #[case] ratio: f64) {
    let report = congestion_report(&grids(3, 3, demand), &grids(3, 3, 4.0), 0.5);
    assert_eq!(report.max_congestion, ratio);
    assert_eq!(report.avg_congestion, ratio);
    assert_eq!(report.h_congestion[0][0], ratio);
    assert!(report.hot_edges.is_empty());
}

#[test]
fn congestion_hotspot_is_the_most_loaded_edge() {
    let mut demand = grids(3, 3, 0.0);
    demand.0[1][1] = 8.0;
    let report = congestion_report(&demand, &grids(3, 3, 4.0), 0.5);
    assert_eq!(report.max_congestion, 2.0);
    assert_eq!(report.hotspot, (1, 1));
    assert_eq!(report.hotspot_axis, Axis::Horizontal);
    assert_eq!(report.hot_edges, [(1, 1, Axis::Horizontal, 2.0)]);
}

#[test]
fn congestion_skips_the_edges_that_lead_off_the_grid() {
    let report = congestion_report(&grids(2, 2, 1.0), &grids(2, 2, 1.0), 0.0);
    assert_eq!(report.h_congestion, [[1.0, 0.0], [1.0, 0.0]]);
    assert_eq!(report.v_congestion, [[1.0, 1.0], [0.0, 0.0]]);
}

/// Tiles as `(placed, capacity)` in rows of `width`.
#[rstest]
#[case::empty(&[(0, 2); 16], 4, 2, (0.0, 0.0), (0, 0), 0)]
#[case::fully_packed(&[(2, 2); 16], 4, 2, (1.0, 1.0), (0, 0), 16)]
#[case::single_hotspot(
    &[(4, 4), (0, 4), (0, 4), (0, 4)], 2, 1, (1.0, 0.25), (0, 0), 1
)]
#[case::window_larger_than_grid(&[(1, 2); 4], 2, 10, (0.5, 0.5), (0, 0), 0)]
#[case::window_steps_by_half(
    &[(0, 2), (0, 2), (0, 2), (0, 2), (2, 2), (2, 2)], 6, 2, (1.0, 2.5 / 6.0), (4, 0), 2
)]
#[case::no_capacity(&[(0, 0); 4], 2, 1, (0.0, 0.0), (0, 0), 0)]
fn sliding_window_density(
    #[case] tiles: &[(u32, u32)],
    #[case] width: i32,
    #[case] window: i32,
    #[case] (max, average): (f64, f64),
    #[case] hotspot: (i32, i32),
    #[case] hot_regions: usize,
) {
    let (placed, capacity): (Vec<u32>, Vec<u32>) = tiles.iter().copied().unzip();
    let height = tiles.len() as i32 / width;
    let report = compute_sliding_window_density(&placed, &capacity, width, height, window);
    assert_eq!(report.max_density, max);
    assert_eq!(report.avg_density, average);
    assert_eq!(report.hotspot, hotspot);
    assert_eq!(report.hot_regions, hot_regions);
}
