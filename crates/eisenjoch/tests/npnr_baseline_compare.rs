//! The wirelength model against nextpnr's `get_net_metric` on one chipdb and placement.
//! `tools/npnr_compare/regen.sh` writes the fixtures: the chipdb, nextpnr's placement and
//! its metric per net. The wirelength metric has no timing weight, so it is a whole
//! number and matches exactly.

mod common;

use std::collections::HashMap;

use common::{fixture_text, placed_npnr_baseline, placed_npnr_baseline_with_top_ports};
use eisenjoch::common::PlaceStrength;
use eisenjoch::context::Context;
use eisenjoch::netlist::NetId;
use eisenjoch::output::routed_json::bel_name;
use eisenjoch::placer::opt_trans::config::SweepMode;
use eisenjoch::placer::opt_trans::{place_opt_trans, OptTransPlacerCfg};
use eisenjoch::placer::place_common::{get_net_metric, MetricType, WirelenT};
use eisenjoch::placer::LegalizerKind;
use rstest::rstest;

/// `name -> wirelength`, plus the total nextpnr reported.
fn load_golden() -> (HashMap<String, WirelenT>, WirelenT) {
    let raw = fixture_text("npnr_baseline/golden_net_metric.txt");
    let mut per_net = HashMap::new();
    let mut total = None;

    for line in raw.lines() {
        let Some((name, value)) = line.rsplit_once('\t') else {
            continue;
        };
        let value: WirelenT = value.trim().parse().expect("golden value is an integer");
        if name == "# total" {
            total = Some(value);
        } else {
            per_net.insert(name.to_owned(), value);
        }
    }
    (per_net, total.expect("golden file records a total"))
}

fn wirelength(ctx: &Context, net: NetId) -> WirelenT {
    get_net_metric(ctx, net, MetricType::Wirelength)
}

#[test]
fn shared_chipdb_is_the_fabric_nextpnr_placed_on() {
    let ctx = placed_npnr_baseline_with_top_ports();
    assert_eq!(ctx.chipdb().width(), 12);
    assert_eq!(ctx.chipdb().height(), 12);
    assert_eq!(ctx.chipdb().num_tiles(), 144);
}

#[test]
fn every_net_matches_nextpnrs_own_get_net_metric() {
    let ctx = placed_npnr_baseline_with_top_ports();
    let (golden, golden_total) = load_golden();

    let mut ours_total: WirelenT = 0;
    let mut checked = 0usize;
    let mut mismatches: Vec<String> = Vec::new();

    for net in ctx.nets() {
        let name = net.name();
        let ours = wirelength(&ctx, net.id());
        ours_total += ours;

        let Some(&want) = golden.get(name) else {
            continue;
        };
        checked += 1;
        if ours != want {
            mismatches.push(format!("  {name}: ours {ours}, nextpnr {want}"));
        }
    }

    assert!(
        checked >= golden.len(),
        "only matched {checked} of {} golden nets by name -- the netlists have diverged",
        golden.len()
    );
    assert!(
        mismatches.is_empty(),
        "{} of {checked} nets disagree with nextpnr:\n{}",
        mismatches.len(),
        mismatches.join("\n")
    );
    assert_eq!(
        ours_total, golden_total,
        "total wirelength must match nextpnr exactly"
    );
    println!("matched {checked} nets, total wirelength {ours_total} (nextpnr: {golden_total})");
}

/// Pins the default opt_trans placement, since drift is a numeric change. The result
/// does not depend on the thread count.
#[test]
fn opt_trans_default_placement_is_pinned() {
    for num_threads in [1, 4, 8, 8] {
        let placement = place_fixture_opt_trans(&OptTransPlacerCfg {
            num_threads,
            max_outer_iters: 6,
            ..OptTransPlacerCfg::default()
        });
        assert_eq!(placement, (151, 0xca3d_80ab_baaf_430a, 460));
    }
    let driver_rooted = place_fixture_opt_trans(&OptTransPlacerCfg {
        num_threads: 4,
        max_outer_iters: 6,
        sweep_mode: SweepMode::JacobiFullscan,
        legalization: LegalizerKind::Sorted,
        ..OptTransPlacerCfg::default()
    });
    assert_eq!(driver_rooted, (151, 0x1933_aa1d_9545_2d00, 482));
}

/// The iteration after the analytic phase needs labels, which that phase never solves for.
#[rstest]
#[case::fitted_field_after(true)]
#[case::solved_labels_after(false)]
fn cells_move_in_the_first_iteration_after_the_analytic_phase(
    #[case] always: bool,
    #[values(1, 2)] until: usize,
) {
    let placed_after = |max_outer_iters: usize| {
        let mut cfg = OptTransPlacerCfg {
            max_outer_iters,
            ..OptTransPlacerCfg::default()
        };
        cfg.analytic.until = until;
        cfg.analytic.always = always;
        cfg.softmin.enabled = false;
        place_fixture_opt_trans(&cfg)
    };
    assert_ne!(placed_after(until), placed_after(until + 1));
}

/// Place the fixture's netlist from scratch.
/// Returns `(cells, FNV-1a of the sorted cell->bel list, total HPWL)`.
fn place_fixture_opt_trans(cfg: &OptTransPlacerCfg) -> (usize, u64, WirelenT) {
    let mut ctx = unplaced_npnr_baseline();
    place_opt_trans(&mut ctx, cfg).expect("opt_trans must place the fixture");

    let mut placed: Vec<(String, String)> = ctx
        .design
        .iter_alive_cells()
        .map(|(_, cell)| {
            let bel = cell.bel.expect("every cell is placed");
            (ctx.name_of(cell.name).to_owned(), bel_name(&ctx, bel))
        })
        .collect();
    placed.sort();
    let hash = placed
        .iter()
        .flat_map(|(cell, bel)| cell.bytes().chain([0]).chain(bel.bytes()).chain([0]))
        .fold(0xcbf2_9ce4_8422_2325, |hash: u64, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        });
    let hpwl = ctx.nets().map(|net| wirelength(&ctx, net.id())).sum();
    (placed.len(), hash, hpwl)
}

/// The fixture with only its bucketless cells, the constant drivers, placed. The constant
/// drivers that the frontend adds repeat the placed ones, so they are removed.
fn unplaced_npnr_baseline() -> Context {
    let mut ctx = placed_npnr_baseline();
    ctx.populate_bel_buckets();
    let bound: Vec<_> = ctx
        .design
        .iter_alive_cells()
        .filter_map(|(id, cell)| Some((id, cell.cell_type, cell.bel?)))
        .collect();
    for (cell, cell_type, bel) in bound {
        ctx.unbind_bel(bel);
        if ctx.bels_for_bucket(cell_type).next().is_none() {
            assert!(ctx.bind_bel(bel, cell, PlaceStrength::Fixed));
        }
    }
    let dangling: Vec<_> = ctx
        .design
        .iter_alive_nets()
        .filter_map(|(_, net)| {
            let cell = ctx.design.cell(net.driver()?.cell);
            let orphan = net.num_users() == 0
                && cell.bel.is_none()
                && ctx.bels_for_bucket(cell.cell_type).next().is_none();
            orphan.then_some((net.name, cell.name))
        })
        .collect();
    for (net, cell) in dangling {
        ctx.design.remove_net(net);
        ctx.design.remove_cell(cell);
    }
    ctx
}
