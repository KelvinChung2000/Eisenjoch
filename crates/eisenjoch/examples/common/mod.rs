//! Set-up and reports that the examples share.
#![expect(dead_code, reason = "each example uses only a part of this module")]
#![expect(
    clippy::print_stderr,
    reason = "the examples report their progress on stderr"
)]

use eisenjoch::chipdb::{parse_constids_inc, BelId, ChipDb};
use eisenjoch::context::Context;
use eisenjoch::env::var;
use eisenjoch::frontend::parse_json;
use eisenjoch::metrics::congestion::estimate_congestion;
use eisenjoch::packer;
use eisenjoch::placer::heap::PlacerHeapCfg;
use eisenjoch::placer::place_common::{get_net_metric, MetricType, WirelenT};
use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

const RSS_SAMPLE_PERIOD: Duration = Duration::from_millis(250);

pub(crate) fn required(name: &str) -> String {
    var(name).unwrap_or_else(|| panic!("{name} must be set"))
}

/// The first `N` command-line arguments. Exits with code 2 when there are fewer.
pub(crate) fn arguments<const N: usize>(usage: &str) -> [String; N] {
    let given: Vec<_> = std::env::args().skip(1).take(N).collect();
    given.try_into().unwrap_or_else(|_| {
        eprintln!("usage: {usage}");
        #[expect(clippy::exit, reason = "code 2 is the convention for wrong usage")]
        std::process::exit(2)
    })
}

/// `constids` is the uarch's `constids.inc`, for a chipdb that omits those strings.
pub(crate) fn load_chipdb(chipdb: impl AsRef<Path>, constids: Option<&Path>) -> ChipDb {
    match constids {
        None => ChipDb::load(chipdb.as_ref()),
        Some(path) => {
            let known = std::fs::read_to_string(path).expect("read constids.inc");
            ChipDb::load_with_known_constids(chipdb.as_ref(), &parse_constids_inc(&known))
        }
    }
    .expect("load chipdb")
}

pub(crate) fn unpacked_context(db: ChipDb, design: impl AsRef<Path>) -> Context {
    let mut ctx = Context::new(db);
    let json = std::fs::read_to_string(design).expect("read design");
    ctx.design = parse_json(&json, &ctx.id_pool).expect("parse design");
    ctx
}

pub(crate) fn packed_context(db: ChipDb, design: impl AsRef<Path>) -> Context {
    let mut ctx = unpacked_context(db, design);
    packer::pack(&mut ctx, None).expect("pack");
    ctx
}

/// Seed 42, with the iteration count of `EISENJOCH_HEAP_MAX_ITERS` when it is set.
pub(crate) fn heap_cfg() -> PlacerHeapCfg {
    let default = PlacerHeapCfg::default();
    PlacerHeapCfg {
        seed: 42,
        max_iterations: var("EISENJOCH_HEAP_MAX_ITERS").unwrap_or(default.max_iterations),
        ..default
    }
}

/// `X{x}Y{y}/{bel}`, the name that nextpnr reads and writes.
pub(crate) fn nextpnr_bel_name(ctx: &Context, bel: BelId) -> String {
    let loc = ctx.chipdb().bel_loc(bel);
    format!("X{}Y{}/{}", loc.x, loc.y, ctx.chipdb().bel_name(bel))
}

pub(crate) fn bels_by_nextpnr_name(ctx: &Context) -> HashMap<String, BelId> {
    ctx.chipdb()
        .bels()
        .map(|bel| (nextpnr_bel_name(ctx, bel), bel))
        .collect()
}

/// Sum of `get_net_metric(WIRELENGTH)` over every net, and the net count.
pub(crate) fn net_metric_wirelength(ctx: &Context) -> (WirelenT, usize) {
    ctx.nets().fold((0, 0), |(total, nets), net| {
        let mut tns = 0.0;
        let wirelength = get_net_metric(ctx, net.id(), MetricType::Wirelength, &mut tns);
        (total + wirelength, nets + 1)
    })
}

/// Prints VmRSS and VmHWM on stderr between the placer's phase markers.
pub(crate) fn spawn_rss_sampler() {
    std::thread::spawn(|| {
        let start = Instant::now();
        loop {
            let status =
                std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
            let megabytes = |name: &str| {
                let value = status.lines().find_map(|line| line.strip_prefix(name));
                value.map_or(0.0, |text| {
                    let kilobytes = text.split_whitespace().next();
                    let kilobytes = kilobytes.and_then(|v| v.parse::<usize>().ok());
                    kilobytes.expect("parse /proc field") as f64 / 1024.0
                })
            };
            eprintln!(
                "RSS_SAMPLE t={:.1}s rss={:.0}MB hwm={:.0}MB",
                start.elapsed().as_secs_f64(),
                megabytes("VmRSS:"),
                megabytes("VmHWM:"),
            );
            std::thread::sleep(RSS_SAMPLE_PERIOD);
        }
    });
}

/// Router-agnostic congestion: one Bresenham line per driver-sink pair against a quarter
/// of the chipdb wire count. Overcounts high fanout; compare only placements of one design.
pub(crate) fn report_congestion(ctx: &Context, tag: &str) {
    let report = estimate_congestion(ctx, 1.0);
    let w = report.h_congestion.first().map_or(0, Vec::len);
    let h = report.h_congestion.len();
    let mut over = 0usize;
    let mut interior_over = 0usize;
    let mut cost = 0.0f64;
    for y in 0..h {
        for x in 0..w {
            for grid in [&report.h_congestion, &report.v_congestion] {
                let ratio = grid[y][x];
                cost += ratio * ratio;
                if ratio > 1.0 {
                    over += 1;
                    if x > 0 && y > 0 && x + 1 < w && y + 1 < h {
                        interior_over += 1;
                    }
                }
            }
        }
    }
    eprintln!(
        "CONGESTION[{tag}] avg={:.4} max={:.1} over_cap={over} interior_over={interior_over} \
cost={cost:.3e}",
        report.avg_congestion, report.max_congestion,
    );
}
