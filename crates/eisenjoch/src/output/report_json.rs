//! The utilization and timing report that Eisenjoch writes as JSON in the schema of nextpnr's
//! `--report`.

use std::collections::BTreeMap;

use rusteda_core::diag;

use crate::common::ClockEdge;
use crate::context::Context;
use crate::report::{
    CheckSummary, ClockFmax, ClockPair, CriticalPath, Diagnostic, PathEndpoint, PathSegment,
    PnrReport, SegmentType, Severity, SourceLocation, Utilization,
};
use crate::sta::{DomainSummary, PathPinReport, PathPoint, PathReport, TimingReport, MHZ_NS};

/// Utilization per BEL type, Fmax per clock, and the slack and worst paths of each clock domain pair.
pub fn pnr_report(ctx: &Context, timing: &TimingReport) -> PnrReport {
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
                ClockFmax {
                    achieved: Some(achieved),
                    constraint: Some(constraint),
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
                slack_ns: Some(path.slack_ns),
                path: segments(ctx, path),
            })
        })
        .collect();
    PnrReport {
        utilization: Some(utilization),
        fmax,
        critical_paths,
        clock_pairs: Some(clock_pairs(timing)),
        diagnostics: Some(timing.diagnostics.iter().map(diagnostic).collect()),
    }
}

fn diagnostic(diag: &diag::Diag) -> Diagnostic {
    Diagnostic {
        severity: match diag.severity {
            diag::Severity::Note => Severity::Note,
            diag::Severity::Warning => Severity::Warning,
            diag::Severity::Error => Severity::Error,
        },
        code: diag.code.clone(),
        message: diag.message.clone(),
        location: diag.location.as_ref().map(|at| SourceLocation {
            file: at.file.clone(),
            line: at.line,
            column: at.column,
        }),
    }
}

fn clock_pairs(timing: &TimingReport) -> Vec<ClockPair> {
    let setup = timing.domains.iter().map(|pair| ClockPair {
        launch: pair.launch.clone(),
        capture: pair.capture.clone(),
        constraint_mhz: MHZ_NS / pair.capture_period_ns,
        setup: Some(check_summary(&pair.summary)),
        hold: None,
    });
    let mut pairs: BTreeMap<(String, String), ClockPair> = setup
        .map(|pair| ((pair.launch.clone(), pair.capture.clone()), pair))
        .collect();
    for pair in &timing.hold {
        pairs
            .entry((pair.launch.clone(), pair.capture.clone()))
            .or_insert_with(|| ClockPair {
                launch: pair.launch.clone(),
                capture: pair.capture.clone(),
                constraint_mhz: MHZ_NS / pair.capture_period_ns,
                setup: None,
                hold: None,
            })
            .hold = Some(check_summary(&pair.summary));
    }
    pairs.into_values().collect()
}

fn check_summary(summary: &DomainSummary) -> CheckSummary {
    CheckSummary {
        wns_ns: summary.wns_ns,
        tns_ns: summary.tns_ns,
        endpoints: summary.endpoints,
        failing_endpoints: summary.failing_endpoints,
    }
}

fn clock_event(edge: ClockEdge, clock: &str) -> String {
    let edge = match edge {
        ClockEdge::Rising => "posedge",
        ClockEdge::Falling => "negedge",
    };
    format!("{edge} {clock}")
}

fn segments(ctx: &Context, path: &PathReport) -> Vec<PathSegment> {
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

fn arc_segment(ctx: &Context, from: &PathPinReport, to: &PathPinReport) -> PathSegment {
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
        .map_or_default(|src| src.as_str().split('|').map(str::to_owned).collect());
    PathSegment {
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
) -> PathSegment {
    PathSegment {
        segment_type,
        delay,
        from: endpoint(ctx, from),
        to: endpoint(ctx, to),
        net: None,
        sources: None,
    }
}

fn endpoint(ctx: &Context, point: PathPoint) -> PathEndpoint {
    match point {
        PathPoint::Pin(pin) => PathEndpoint {
            cell: ctx.cell(pin.cell).name().to_owned(),
            port: ctx.name_of(pin.port).to_owned(),
            loc: ctx.cell_loc(pin.cell).map(|loc| [loc.x, loc.y]),
        },
        PathPoint::NextCycle(point) => PathEndpoint {
            cell: point.register_name(ctx),
            port: point.side.port_name().to_owned(),
            loc: None,
        },
    }
}
