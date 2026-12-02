mod common;

use eisenjoch::chipdb::BelId;
use eisenjoch::common::PlaceStrength;
use eisenjoch::metrics::{
    accumulate_edge_crossings, bresenham_line, compute_bbox, compute_congestion_ratios,
    compute_sliding_window_density, estimate_congestion, net_hpwl, net_line_estimate,
    placement_density, total_hpwl, Axis, BoundingBox,
};
use eisenjoch::netlist::PortType;

#[test]
fn bresenham_horizontal() {
    let points = bresenham_line(0, 0, 3, 0);
    assert_eq!(points, vec![(0, 0), (1, 0), (2, 0), (3, 0)]);
}

#[test]
fn bresenham_vertical() {
    let points = bresenham_line(0, 0, 0, 3);
    assert_eq!(points, vec![(0, 0), (0, 1), (0, 2), (0, 3)]);
}

#[test]
fn bresenham_diagonal() {
    let points = bresenham_line(0, 0, 3, 3);
    assert_eq!(points, vec![(0, 0), (1, 1), (2, 2), (3, 3)]);
}

#[test]
fn bresenham_steep() {
    let points = bresenham_line(0, 0, 1, 3);
    assert_eq!(points.len(), 4);
    for i in 1..points.len() {
        let dy = (points[i].1 - points[i - 1].1).abs();
        assert_eq!(dy, 1, "each step should advance y by 1 for a steep line");
    }
    assert_eq!(points.first(), Some(&(0, 0)));
    assert_eq!(points.last(), Some(&(1, 3)));
}

#[test]
fn bresenham_single_point() {
    let points = bresenham_line(2, 3, 2, 3);
    assert_eq!(points, vec![(2, 3)]);
}

#[test]
fn bresenham_negative() {
    let points = bresenham_line(3, 3, 0, 0);
    assert_eq!(points.len(), 4);
    assert_eq!(points.last(), Some(&(0, 0)));
}

#[test]
fn bresenham_start_end_match() {
    let cases = vec![
        (0, 0, 3, 0),
        (0, 0, 0, 3),
        (0, 0, 3, 3),
        (0, 0, 1, 3),
        (2, 3, 2, 3),
        (3, 3, 0, 0),
    ];
    for (x0, y0, x1, y1) in cases {
        let points = bresenham_line(x0, y0, x1, y1);
        assert_eq!(
            points.first(),
            Some(&(x0, y0)),
            "first point should be start for ({x0},{y0})->({x1},{y1})"
        );
        assert_eq!(
            points.last(),
            Some(&(x1, y1)),
            "last point should be end for ({x0},{y0})->({x1},{y1})"
        );
    }
}

#[test]
fn congestion_no_nets() {
    let ctx = common::make_context();
    let report = estimate_congestion(&ctx, 0.5);
    assert_eq!(report.max_congestion, 0.0);
}

#[test]
fn congestion_same_direction_nets() {
    let mut ctx = common::make_context();
    ctx.populate_bel_buckets();

    let cell_type = ctx.id("LUT6");
    let out_port = ctx.id("Q");
    let in_port = ctx.id("A");

    let cell_a_name = ctx.id("cell_a");
    let cell_b_name = ctx.id("cell_b");
    let cell_a = ctx.design.add_cell(cell_a_name, cell_type);
    let cell_b = ctx.design.add_cell(cell_b_name, cell_type);

    ctx.design
        .cell_edit(cell_a)
        .add_port(out_port, PortType::Out);
    ctx.design.cell_edit(cell_b).add_port(in_port, PortType::In);

    let net1_name = ctx.id("net_1");
    let net1 = ctx.design.add_net(net1_name);
    ctx.design.net_edit(net1).set_driver(cell_a, out_port);
    ctx.design
        .cell_edit(cell_a)
        .set_port_net(out_port, Some(net1), None);
    let user1 = ctx.design.net_edit(net1).add_user(cell_b, in_port);
    ctx.design
        .cell_edit(cell_b)
        .set_port_net(in_port, Some(net1), Some(user1));

    let cell_c_name = ctx.id("cell_c");
    let cell_d_name = ctx.id("cell_d");
    let cell_c = ctx.design.add_cell(cell_c_name, cell_type);
    let cell_d = ctx.design.add_cell(cell_d_name, cell_type);

    ctx.design
        .cell_edit(cell_c)
        .add_port(out_port, PortType::Out);
    ctx.design.cell_edit(cell_d).add_port(in_port, PortType::In);

    let net2_name = ctx.id("net_2");
    let net2 = ctx.design.add_net(net2_name);
    ctx.design.net_edit(net2).set_driver(cell_c, out_port);
    ctx.design
        .cell_edit(cell_c)
        .set_port_net(out_port, Some(net2), None);
    let user2 = ctx.design.net_edit(net2).add_user(cell_d, in_port);
    ctx.design
        .cell_edit(cell_d)
        .set_port_net(in_port, Some(net2), Some(user2));

    // The test chipdb is a 2x2 grid with one BEL per tile; tile t is (t % 2, t / 2).
    ctx.bind_bel(BelId::new(0, 0), cell_a, PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(1, 0), cell_b, PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(2, 0), cell_c, PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(3, 0), cell_d, PlaceStrength::Placer);

    let report = estimate_congestion(&ctx, 0.0);

    assert!(
        report.h_demand[0][0] >= 1.0,
        "east edge at (0,0) should have demand from net1: got {}",
        report.h_demand[0][0]
    );
    assert!(
        report.h_demand[1][0] >= 1.0,
        "east edge at (0,1) should have demand from net2: got {}",
        report.h_demand[1][0]
    );
    assert!(
        report.max_congestion > 0.0,
        "max congestion should be > 0 with placed nets"
    );
}

#[test]
fn congestion_parallel_nets_in_different_rows() {
    let mut ctx = common::make_context();
    ctx.populate_bel_buckets();

    let cell_type = ctx.id("LUT6");
    let out_port = ctx.id("Q");
    let in_port = ctx.id("A");

    let names: Vec<_> = (0..4).map(|i| ctx.id(&format!("c{i}"))).collect();
    let cells: Vec<_> = names
        .iter()
        .map(|&n| ctx.design.add_cell(n, cell_type))
        .collect();

    ctx.design
        .cell_edit(cells[0])
        .add_port(out_port, PortType::Out);
    ctx.design
        .cell_edit(cells[1])
        .add_port(in_port, PortType::In);
    let net1_name = ctx.id("n1");
    let net1 = ctx.design.add_net(net1_name);
    ctx.design.net_edit(net1).set_driver(cells[0], out_port);
    ctx.design
        .cell_edit(cells[0])
        .set_port_net(out_port, Some(net1), None);
    let u1 = ctx.design.net_edit(net1).add_user(cells[1], in_port);
    ctx.design
        .cell_edit(cells[1])
        .set_port_net(in_port, Some(net1), Some(u1));

    ctx.design
        .cell_edit(cells[2])
        .add_port(out_port, PortType::Out);
    ctx.design
        .cell_edit(cells[3])
        .add_port(in_port, PortType::In);
    let net2_name = ctx.id("n2");
    let net2 = ctx.design.add_net(net2_name);
    ctx.design.net_edit(net2).set_driver(cells[2], out_port);
    ctx.design
        .cell_edit(cells[2])
        .set_port_net(out_port, Some(net2), None);
    let u2 = ctx.design.net_edit(net2).add_user(cells[3], in_port);
    ctx.design
        .cell_edit(cells[3])
        .set_port_net(in_port, Some(net2), Some(u2));

    ctx.bind_bel(BelId::new(0, 0), cells[0], PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(1, 0), cells[1], PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(2, 0), cells[2], PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(3, 0), cells[3], PlaceStrength::Placer);

    let report = estimate_congestion(&ctx, 0.0);

    assert!(
        report.h_demand[0][0] >= 1.0,
        "net1 should contribute h_demand at (0,0)"
    );
    assert!(
        report.h_demand[1][0] >= 1.0,
        "net2 should contribute h_demand at (0,1)"
    );
    let total_v: f64 = report.v_demand.iter().flat_map(|r| r.iter()).sum();
    assert_eq!(
        total_v, 0.0,
        "no vertical edge crossings expected for purely horizontal nets"
    );
}

#[test]
fn density_empty() {
    let ctx = common::make_context();
    let report = placement_density(&ctx, 1);
    assert_eq!(report.max_density, 0.0);
}

#[test]
fn density_with_placement() {
    let mut ctx = common::make_context_with_cells(2);
    let cell0 = ctx.design.cell_by_name(ctx.id("cell_0")).unwrap();
    let cell1 = ctx.design.cell_by_name(ctx.id("cell_1")).unwrap();

    ctx.bind_bel(BelId::new(0, 0), cell0, PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(1, 0), cell1, PlaceStrength::Placer);

    let report = placement_density(&ctx, 1);
    assert!(
        report.max_density > 0.0,
        "max_density should be positive when cells are placed"
    );
}

#[test]
fn bbox_contains() {
    let bb = BoundingBox {
        x0: 1,
        y0: 2,
        x1: 5,
        y1: 7,
    };
    assert!(bb.contains(1, 2));
    assert!(bb.contains(5, 7));
    assert!(bb.contains(3, 4));
    assert!(!bb.contains(0, 2));
    assert!(!bb.contains(1, 1));
    assert!(!bb.contains(6, 4));
    assert!(!bb.contains(3, 8));
}

#[test]
fn bbox_compute() {
    let mut ctx = common::make_context_with_cells(2);
    let cell0 = ctx.design.cell_by_name(ctx.id("cell_0")).unwrap();
    let cell1 = ctx.design.cell_by_name(ctx.id("cell_1")).unwrap();

    ctx.bind_bel(BelId::new(0, 0), cell0, PlaceStrength::Placer); // (0,0)
    ctx.bind_bel(BelId::new(3, 0), cell1, PlaceStrength::Placer); // (1,1)

    let net_idx = ctx.design.net_by_name(ctx.id("net_0")).unwrap();
    let bb = compute_bbox(&ctx, net_idx, 0);

    assert_eq!(bb.x0, 0);
    assert_eq!(bb.y0, 0);
    assert_eq!(bb.x1, 1);
    assert_eq!(bb.y1, 1);
    assert!(bb.contains(0, 0));
    assert!(bb.contains(1, 1));
}

#[test]
fn hpwl_unplaced_is_zero() {
    let ctx = common::make_context_with_cells(2);
    let net_idx = ctx.design.net_by_name(ctx.id("net_0")).unwrap();
    assert_eq!(net_hpwl(&ctx, net_idx), 0.0);
}

#[test]
fn hpwl_placed_net() {
    let mut ctx = common::make_context_with_cells(2);
    let cell0 = ctx.design.cell_by_name(ctx.id("cell_0")).unwrap();
    let cell1 = ctx.design.cell_by_name(ctx.id("cell_1")).unwrap();

    ctx.bind_bel(BelId::new(0, 0), cell0, PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(3, 0), cell1, PlaceStrength::Placer);

    let net_idx = ctx.design.net_by_name(ctx.id("net_0")).unwrap();
    assert_eq!(net_hpwl(&ctx, net_idx), 2.0);
}

#[test]
fn total_hpwl_matches_sum() {
    let mut ctx = common::make_context_with_cells(3);
    let cell0 = ctx.design.cell_by_name(ctx.id("cell_0")).unwrap();
    let cell1 = ctx.design.cell_by_name(ctx.id("cell_1")).unwrap();
    let cell2 = ctx.design.cell_by_name(ctx.id("cell_2")).unwrap();

    ctx.bind_bel(BelId::new(0, 0), cell0, PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(1, 0), cell1, PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(3, 0), cell2, PlaceStrength::Placer);

    let net_idx = ctx.design.net_by_name(ctx.id("net_0")).unwrap();
    let single = net_hpwl(&ctx, net_idx);
    let total = total_hpwl(&ctx);

    assert_eq!(total, single);
}

#[test]
fn line_estimate_counts_unique_edge_crossings_on_path() {
    let mut ctx = common::make_context_with_cells(2);
    let cell0 = ctx.design.cell_by_name(ctx.id("cell_0")).unwrap();
    let cell1 = ctx.design.cell_by_name(ctx.id("cell_1")).unwrap();

    ctx.bind_bel(BelId::new(0, 0), cell0, PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(1, 0), cell1, PlaceStrength::Placer);

    let net_idx = ctx.design.net_by_name(ctx.id("net_0")).unwrap();

    assert_eq!(net_line_estimate(&ctx, net_idx), 1.0);
}

#[test]
fn line_estimate_deduplicates_edges_across_sink_paths() {
    let mut ctx = common::make_context_with_cells(3);
    let cell0 = ctx.design.cell_by_name(ctx.id("cell_0")).unwrap();
    let cell1 = ctx.design.cell_by_name(ctx.id("cell_1")).unwrap();
    let cell2 = ctx.design.cell_by_name(ctx.id("cell_2")).unwrap();

    ctx.bind_bel(BelId::new(0, 0), cell0, PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(1, 0), cell1, PlaceStrength::Placer);
    ctx.bind_bel(BelId::new(3, 0), cell2, PlaceStrength::Placer);

    let net_idx = ctx.design.net_by_name(ctx.id("net_0")).unwrap();

    assert_eq!(net_line_estimate(&ctx, net_idx), 2.0);
}

#[test]
fn edge_crossings_eastward() {
    let points = bresenham_line(0, 0, 2, 0);
    let mut h = vec![vec![0.0; 3]; 1];
    let mut v = vec![vec![0.0; 3]; 1];
    accumulate_edge_crossings(&points, 3, 1, &mut h, &mut v, 1.0);
    assert_eq!(h[0][0], 1.0, "east edge at (0,0)");
    assert_eq!(h[0][1], 1.0, "east edge at (1,0)");
    assert_eq!(h[0][2], 0.0, "no east edge at boundary");
    let total_v: f64 = v.iter().flat_map(|r| r.iter()).sum();
    assert_eq!(total_v, 0.0, "no vertical crossings for horizontal line");
}

#[test]
fn edge_crossings_westward() {
    let points = bresenham_line(2, 0, 0, 0);
    let mut h = vec![vec![0.0; 3]; 1];
    let mut v = vec![vec![0.0; 3]; 1];
    accumulate_edge_crossings(&points, 3, 1, &mut h, &mut v, 1.0);
    assert_eq!(h[0][0], 1.0, "east edge at (0,0) crossed westward");
    assert_eq!(h[0][1], 1.0, "east edge at (1,0) crossed westward");
}

#[test]
fn edge_crossings_southward() {
    let points = bresenham_line(0, 0, 0, 2);
    let mut h = vec![vec![0.0; 1]; 3];
    let mut v = vec![vec![0.0; 1]; 3];
    accumulate_edge_crossings(&points, 1, 3, &mut h, &mut v, 1.0);
    assert_eq!(v[0][0], 1.0, "south edge at (0,0)");
    assert_eq!(v[1][0], 1.0, "south edge at (0,1)");
    let total_h: f64 = h.iter().flat_map(|r| r.iter()).sum();
    assert_eq!(total_h, 0.0, "no horizontal crossings for vertical line");
}

#[test]
fn edge_crossings_diagonal() {
    let points = bresenham_line(0, 0, 2, 2);
    let mut h = vec![vec![0.0; 3]; 3];
    let mut v = vec![vec![0.0; 3]; 3];
    accumulate_edge_crossings(&points, 3, 3, &mut h, &mut v, 1.0);
    let total_h: f64 = h.iter().flat_map(|r| r.iter()).sum();
    let total_v: f64 = v.iter().flat_map(|r| r.iter()).sum();
    assert_eq!(total_h, 2.0, "diagonal crosses 2 east edges");
    assert_eq!(total_v, 2.0, "diagonal crosses 2 south edges");
}

#[test]
fn edge_crossings_same_point() {
    let points = bresenham_line(1, 1, 1, 1);
    let mut h = vec![vec![0.0; 3]; 3];
    let mut v = vec![vec![0.0; 3]; 3];
    accumulate_edge_crossings(&points, 3, 3, &mut h, &mut v, 1.0);
    let total: f64 = h
        .iter()
        .flat_map(|r| r.iter())
        .chain(v.iter().flat_map(|r| r.iter()))
        .sum();
    assert_eq!(total, 0.0, "single point has no crossings");
}

#[test]
fn edge_crossings_multiple_nets_same_direction() {
    let points = bresenham_line(0, 0, 2, 0);
    let mut h = vec![vec![0.0; 3]; 1];
    let mut v = vec![vec![0.0; 3]; 1];
    accumulate_edge_crossings(&points, 3, 1, &mut h, &mut v, 1.0);
    accumulate_edge_crossings(&points, 3, 1, &mut h, &mut v, 1.0);
    assert_eq!(h[0][0], 2.0, "two nets crossing same east edge");
    assert_eq!(h[0][1], 2.0, "two nets crossing same east edge");
}

#[test]
fn edge_crossings_perpendicular_no_interference() {
    let mut h = vec![vec![0.0; 3]; 3];
    let mut v = vec![vec![0.0; 3]; 3];
    let points_h = bresenham_line(0, 1, 2, 1);
    accumulate_edge_crossings(&points_h, 3, 3, &mut h, &mut v, 1.0);
    let points_v = bresenham_line(1, 0, 1, 2);
    accumulate_edge_crossings(&points_v, 3, 3, &mut h, &mut v, 1.0);
    assert_eq!(h[1][0], 1.0);
    assert_eq!(h[1][1], 1.0);
    assert_eq!(v[0][1], 1.0);
    assert_eq!(v[1][1], 1.0);
}

#[test]
fn congestion_ratios_zero_demand() {
    let h_demand = vec![vec![0.0; 3]; 3];
    let v_demand = vec![vec![0.0; 3]; 3];
    let h_cap = vec![vec![4.0; 3]; 3];
    let v_cap = vec![vec![4.0; 3]; 3];
    let result = compute_congestion_ratios(&h_demand, &v_demand, &h_cap, &v_cap, 0.5);
    assert_eq!(result.max_congestion, 0.0);
    assert_eq!(result.avg_congestion, 0.0);
    assert!(result.hot_edges.is_empty());
}

#[test]
fn congestion_ratios_uniform_demand() {
    let h_demand = vec![vec![2.0; 3]; 3];
    let v_demand = vec![vec![2.0; 3]; 3];
    let h_cap = vec![vec![4.0; 3]; 3];
    let v_cap = vec![vec![4.0; 3]; 3];
    let result = compute_congestion_ratios(&h_demand, &v_demand, &h_cap, &v_cap, 0.5);
    assert!((result.max_congestion - 0.5).abs() < 1e-10);
    assert!((result.avg_congestion - 0.5).abs() < 1e-10);
    assert!((result.h_congestion[0][0] - 0.5).abs() < 1e-10);
}

#[test]
fn congestion_ratios_hotspot_detection() {
    let mut h_demand = vec![vec![0.0; 3]; 3];
    let v_demand = vec![vec![0.0; 3]; 3];
    h_demand[1][1] = 8.0;
    let h_cap = vec![vec![4.0; 3]; 3];
    let v_cap = vec![vec![4.0; 3]; 3];
    let result = compute_congestion_ratios(&h_demand, &v_demand, &h_cap, &v_cap, 0.5);
    assert!((result.max_congestion - 2.0).abs() < 1e-10, "8/4 = 2.0");
    assert_eq!(result.hotspot, (1, 1));
    assert_eq!(result.hotspot_axis, Axis::Horizontal);
    assert!(
        !result.hot_edges.is_empty(),
        "should have hot edges above threshold 0.5"
    );
}

#[test]
fn congestion_ratios_boundary_edges_excluded() {
    // On a 2x2 grid the x=1 east edges and y=1 south edges lead off the grid.
    let h_demand = vec![vec![1.0; 2]; 2];
    let v_demand = vec![vec![1.0; 2]; 2];
    let h_cap = vec![vec![1.0; 2]; 2];
    let v_cap = vec![vec![1.0; 2]; 2];
    let result = compute_congestion_ratios(&h_demand, &v_demand, &h_cap, &v_cap, 0.0);
    assert_eq!(
        result.h_congestion[0][1], 0.0,
        "boundary east edge not computed"
    );
    assert_eq!(
        result.h_congestion[1][1], 0.0,
        "boundary east edge not computed"
    );
    assert_eq!(
        result.v_congestion[1][0], 0.0,
        "boundary south edge not computed"
    );
    assert_eq!(
        result.v_congestion[1][1], 0.0,
        "boundary south edge not computed"
    );
    assert!(
        (result.h_congestion[0][0] - 1.0).abs() < 1e-10,
        "interior east edge"
    );
    assert!(
        (result.v_congestion[0][0] - 1.0).abs() < 1e-10,
        "interior south edge"
    );
}

#[test]
fn density_window_empty_grid() {
    let tile_placed = vec![0u32; 16];
    let tile_capacity = vec![2u32; 16];
    let report = compute_sliding_window_density(&tile_placed, &tile_capacity, 4, 4, 2);
    assert_eq!(report.max_density, 0.0);
    assert_eq!(report.avg_density, 0.0);
    assert_eq!(report.hot_regions, 0);
}

#[test]
fn density_window_fully_packed() {
    let tile_placed = vec![2u32; 16];
    let tile_capacity = vec![2u32; 16];
    let report = compute_sliding_window_density(&tile_placed, &tile_capacity, 4, 4, 2);
    assert!(
        (report.max_density - 1.0).abs() < 1e-10,
        "all tiles full = density 1.0"
    );
    assert!((report.avg_density - 1.0).abs() < 1e-10);
}

#[test]
fn density_window_single_hotspot() {
    let mut tile_placed = vec![0u32; 16];
    let tile_capacity = vec![4u32; 16];
    tile_placed[0] = 4;
    let report = compute_sliding_window_density(&tile_placed, &tile_capacity, 4, 4, 1);
    assert!(
        (report.max_density - 1.0).abs() < 1e-10,
        "hotspot tile is fully packed"
    );
    assert_eq!(report.hotspot, (0, 0));
    assert!(report.hot_regions <= 1);
}

#[test]
fn density_window_larger_than_grid() {
    let tile_placed = vec![1u32; 4];
    let tile_capacity = vec![2u32; 4];
    let report = compute_sliding_window_density(&tile_placed, &tile_capacity, 2, 2, 10);
    assert!((report.max_density - 0.5).abs() < 1e-10);
}

#[test]
fn density_window_step_coverage() {
    // window=2 steps by 1, so windows start at x = 0..=4.
    let tile_placed = vec![0, 0, 0, 0, 2, 2];
    let tile_capacity = vec![2u32; 6];
    let report = compute_sliding_window_density(&tile_placed, &tile_capacity, 6, 1, 2);
    assert!((report.max_density - 1.0).abs() < 1e-10);
    assert_eq!(report.hotspot, (4, 0));
}

#[test]
fn density_zero_capacity_tiles_skipped() {
    let tile_placed = vec![0u32; 4];
    let tile_capacity = vec![0, 0, 0, 0];
    let report = compute_sliding_window_density(&tile_placed, &tile_capacity, 2, 2, 1);
    assert_eq!(report.max_density, 0.0);
    assert_eq!(report.avg_density, 0.0);
}

#[test]
fn bresenham_all_octants_correct_length() {
    // For a line from origin to (dx, dy), length should be max(|dx|, |dy|) + 1
    let cases = vec![
        (0, 0, 5, 0),
        (0, 0, -5, 0),
        (0, 0, 0, 5),
        (0, 0, 0, -5),
        (0, 0, 5, 5),
        (0, 0, -5, -5),
        (0, 0, 5, 3),
        (0, 0, 3, 5),
        (0, 0, -5, 3),
        (0, 0, 3, -5),
    ];
    for (x0, y0, x1, y1) in cases {
        let points = bresenham_line(x0, y0, x1, y1);
        let expected_len = (x1 - x0).abs().max((y1 - y0).abs()) + 1;
        assert_eq!(
            points.len(),
            expected_len as usize,
            "line ({x0},{y0})->({x1},{y1}): expected {expected_len} points, got {}",
            points.len()
        );
    }
}

#[test]
fn bresenham_continuity() {
    let cases = vec![(0, 0, 7, 3), (0, 0, 3, 7), (5, 5, -2, -3), (0, 0, 10, 1)];
    for (x0, y0, x1, y1) in cases {
        let points = bresenham_line(x0, y0, x1, y1);
        for pair in points.windows(2) {
            let dx = (pair[1].0 - pair[0].0).abs();
            let dy = (pair[1].1 - pair[0].1).abs();
            assert!(
                dx <= 1 && dy <= 1,
                "line ({x0},{y0})->({x1},{y1}): non-adjacent step ({},{})->({},{})",
                pair[0].0,
                pair[0].1,
                pair[1].0,
                pair[1].1
            );
        }
    }
}

#[test]
fn bresenham_symmetry() {
    // A->B is the reverse of B->A.
    let (x0, y0, x1, y1) = (0, 0, 7, 3);
    let forward = bresenham_line(x0, y0, x1, y1);
    let backward = bresenham_line(x1, y1, x0, y0);
    let mut reversed = backward.clone();
    reversed.reverse();
    assert_eq!(
        forward, reversed,
        "forward and reversed backward should match"
    );
}
