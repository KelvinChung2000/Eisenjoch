//! The utilization and timing report in the JSON schema of nextpnr's `--report`, as its
//! `Context::writeJsonReport` writes it.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::common::ClockEdge;
use crate::context::Context;
use crate::sta::{PathPinReport, PathPoint, PathReport, TimingReport};

const MHZ_NS: f64 = 1000.0;

#[derive(Serialize)]
struct Report {
    utilization: BTreeMap<String, Utilization>,
    fmax: BTreeMap<String, Fmax>,
    critical_paths: Vec<CriticalPath>,
}

#[derive(Serialize)]
struct Utilization {
    used: usize,
    available: usize,
}

#[derive(Serialize)]
struct Fmax {
    achieved: f64,
    constraint: f64,
}

#[derive(Serialize)]
struct CriticalPath {
    from: String,
    to: String,
    path: Vec<Segment>,
}

#[derive(Serialize)]
#[serde(rename_all = "kebab-case")]
enum SegmentType {
    ClkToQ,
    Source,
    Logic,
    Routing,
    Setup,
    ClkSkew,
}

#[derive(Serialize)]
struct Segment {
    #[serde(rename = "type")]
    segment_type: SegmentType,
    delay: f64,
    from: Endpoint,
    to: Endpoint,
    #[serde(skip_serializing_if = "Option::is_none")]
    net: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sources: Option<Vec<String>>,
}

#[derive(Serialize)]
struct Endpoint {
    cell: String,
    port: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    loc: Option<[i32; 2]>,
}

/// Utilization per BEL type, Fmax per clock and the worst path of each clock domain pair.
pub fn report_json(ctx: &Context, timing: &TimingReport) -> serde_json::Value {
    let utilization = ctx
        .utilization_report()
        .rows
        .into_iter()
        .map(|row| {
            let usage = Utilization {
                used: row.used,
                available: row.available,
            };
            (row.resource, usage)
        })
        .collect();
    let fmax = timing
        .domains
        .iter()
        .filter_map(|domain| {
            let achieved = domain.fmax_mhz?;
            let constraint = MHZ_NS / domain.capture_period_ns;
            Some((
                domain.capture.clone(),
                Fmax {
                    achieved,
                    constraint,
                },
            ))
        })
        .collect();
    let critical_paths = timing
        .domains
        .iter()
        .flat_map(|domain| {
            domain.worst_paths.iter().map(|path| CriticalPath {
                from: clock_event(path.launch_edge, &domain.launch),
                to: clock_event(path.capture_edge, &domain.capture),
                path: segments(ctx, path),
            })
        })
        .collect();
    let report = Report {
        utilization,
        fmax,
        critical_paths,
    };
    serde_json::to_value(report).expect("string-keyed maps of numbers serialise")
}

fn clock_event(edge: ClockEdge, clock: &str) -> String {
    let edge = match edge {
        ClockEdge::Rising => "posedge",
        ClockEdge::Falling => "negedge",
    };
    format!("{edge} {clock}")
}

fn segments(ctx: &Context, path: &PathReport) -> Vec<Segment> {
    let first = path
        .pins
        .first()
        .expect("RustSTA reports a path's start pin");
    let last = path
        .pins
        .last()
        .expect("RustSTA reports a path's start pin");
    let start = match path.launch_clock_pin {
        Some(clock_pin) => segment(
            ctx,
            SegmentType::ClkToQ,
            first.delay_ns,
            PathPoint::Pin(clock_pin),
            first.point,
        ),
        None => segment(
            ctx,
            SegmentType::Source,
            first.delay_ns,
            first.point,
            first.point,
        ),
    };
    let arcs = path
        .pins
        .windows(2)
        .map(|arc| arc_segment(ctx, &arc[0], &arc[1]));
    let setup = segment(
        ctx,
        SegmentType::Setup,
        path.setup_ns,
        last.point,
        last.point,
    );
    let skew = (path.clock_skew_ns != 0.0).then(|| {
        segment(
            ctx,
            SegmentType::ClkSkew,
            path.clock_skew_ns,
            path.launch_clock_pin.map_or(first.point, PathPoint::Pin),
            last.point,
        )
    });
    skew.into_iter()
        .chain(std::iter::once(start))
        .chain(arcs)
        .chain(std::iter::once(setup))
        .collect()
}

fn arc_segment(ctx: &Context, from: &PathPinReport, to: &PathPinReport) -> Segment {
    let driven_net = match from.point {
        PathPoint::Pin(pin) => ctx
            .design
            .cell(pin.cell)
            .port_net(pin.port)
            .map(|net| ctx.design.net(net))
            .filter(|net| net.driver() == Some(pin)),
        PathPoint::NextCycle(point) => Some(ctx.design.net(point.sink.net)),
    };
    let Some(net) = driven_net else {
        return segment(ctx, SegmentType::Logic, to.delay_ns, from.point, to.point);
    };
    let sources = net
        .attrs
        .get(&ctx.id("src"))
        .map(|src| src.as_str().split('|').map(str::to_owned).collect())
        .unwrap_or_default();
    Segment {
        net: Some(ctx.name_of(net.name).to_owned()),
        sources: Some(sources),
        ..segment(ctx, SegmentType::Routing, to.delay_ns, from.point, to.point)
    }
}

fn segment(
    ctx: &Context,
    segment_type: SegmentType,
    delay: f64,
    from: PathPoint,
    to: PathPoint,
) -> Segment {
    Segment {
        segment_type,
        delay,
        from: endpoint(ctx, from),
        to: endpoint(ctx, to),
        net: None,
        sources: None,
    }
}

fn endpoint(ctx: &Context, point: PathPoint) -> Endpoint {
    match point {
        PathPoint::Pin(pin) => Endpoint {
            cell: ctx.name_of(ctx.design.cell(pin.cell).name).to_owned(),
            port: ctx.name_of(pin.port).to_owned(),
            loc: ctx.cell_loc(pin.cell).map(|loc| [loc.x, loc.y]),
        },
        PathPoint::NextCycle(point) => Endpoint {
            cell: point.register_name(ctx),
            port: point.side.port_name().to_owned(),
            loc: None,
        },
    }
}
