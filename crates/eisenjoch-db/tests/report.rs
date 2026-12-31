use std::collections::BTreeMap;

use eisenjoch_db::report::{
    CheckSummary, ClockFmax, ClockPair, CriticalPath, Diagnostic, PathEndpoint, PathSegment,
    PnrReport, SegmentType, Severity, SourceLocation, Utilization,
};
use rstest::rstest;
use serde_json::{json, Value};
use ts_rs::{Config, TS};

fn nextpnr_ecp5() -> Value {
    json!({
        "critical_paths": [
            {
                "from": "posedge clk",
                "path": [
                    {
                        "delay": 0.5249999761581421,
                        "from": { "cell": "count_FF_6", "loc": [69, 30], "port": "Q" },
                        "to": { "cell": "count_FF_6", "loc": [69, 30], "port": "Q" },
                        "type": "clk-to-q",
                    },
                    {
                        "delay": 0.4959999918937683,
                        "from": { "cell": "count_FF_6", "loc": [69, 30], "port": "Q" },
                        "net": "count[1]",
                        "sources": ["fixture.v:2.13-2.18"],
                        "to": { "cell": "a_COMB1", "loc": [69, 30], "port": "B" },
                        "type": "routing",
                    },
                    {
                        "delay": 0,
                        "from": { "cell": "count_FF", "loc": [70, 30], "port": "DI" },
                        "to": { "cell": "count_FF", "loc": [70, 30], "port": "DI" },
                        "type": "setup",
                    },
                ],
                "to": "posedge clk",
            },
            { "from": "<async>", "path": [], "to": "<async>" },
        ],
        "detailed_net_timings": [],
        "fmax": {
            "clk": { "achieved": 417.3622741699219, "constraint": 12 },
            "unlimited": { "achieved": null, "constraint": 12 },
        },
        "utilization": { "ALU54B": { "available": 14, "used": 0 } },
    })
}

fn earlier_eisenjoch() -> Value {
    json!({
        "critical_paths": [{
            "from": "posedge clk",
            "path": [
                {
                    "delay": 0.52,
                    "from": { "cell": "clk_DFF_2", "loc": [1, 1], "port": "Q" },
                    "net": "clk_DFF_D[2]",
                    "sources": [],
                    "to": { "cell": "led_LUT6", "loc": [1, 1], "port": "I[2]" },
                    "type": "routing",
                },
                {
                    "delay": 0.1,
                    "from": { "cell": "q$user0$next_cycle0", "port": "capture" },
                    "to": { "cell": "q$user0$next_cycle0", "port": "capture" },
                    "type": "setup",
                },
            ],
            "to": "posedge clk",
        }],
        "fmax": { "clk": { "achieved": -673.4006734006734, "constraint": 100.0 } },
        "utilization": { "LUT6": { "available": 512, "used": 5 } },
    })
}

fn without_utilization() -> Value {
    json!({
        "critical_paths": [],
        "fmax": { "clk": { "achieved": 196.07843137254898 } },
    })
}

#[test]
fn a_nextpnr_report_lacks_what_eisenjoch_adds() {
    let report: PnrReport = serde_json::from_value(nextpnr_ecp5()).unwrap();

    assert_eq!(report.clock_pairs, None);
    assert_eq!(report.diagnostics, None);
    let [clocked, asynchronous] = &report.critical_paths[..] else {
        panic!("two critical paths: {report:?}");
    };
    assert_eq!((clocked.slack_ns, asynchronous.slack_ns), (None, None));
    let types: Vec<SegmentType> = clocked.path.iter().map(|s| s.segment_type).collect();
    assert_eq!(
        types,
        [
            SegmentType::ClkToQ,
            SegmentType::Routing,
            SegmentType::Setup
        ]
    );
    assert_eq!(report.fmax["clk"].achieved, Some(417.3622741699219));
    assert_eq!(report.fmax["unlimited"].achieved, None);
    assert_eq!(report.fmax["unlimited"].constraint, Some(12.0));
}

#[rstest]
#[case::earlier_eisenjoch(earlier_eisenjoch())]
#[case::without_utilization(without_utilization())]
fn an_earlier_report_opens_and_keeps_its_keys(#[case] json: Value) {
    let report: PnrReport = serde_json::from_value(json.clone()).unwrap();

    assert_eq!(report.clock_pairs, None);
    assert!(report.critical_paths.iter().all(|p| p.slack_ns.is_none()));
    assert_eq!(serde_json::to_value(&report).unwrap(), json);
}

#[test]
fn a_report_reads_back_as_it_was_written() {
    let pin = |cell: &str, loc| PathEndpoint {
        cell: cell.to_owned(),
        port: "D".to_owned(),
        loc,
    };
    let check = |wns_ns: f64| CheckSummary {
        wns_ns,
        tns_ns: 3.0 * wns_ns,
        endpoints: 7,
        failing_endpoints: 3,
    };
    let report = PnrReport {
        utilization: Some(BTreeMap::from([(
            "LUT6".to_owned(),
            Utilization {
                used: 5,
                available: 512,
            },
        )])),
        fmax: BTreeMap::from([(
            "clk".to_owned(),
            ClockFmax {
                achieved: Some(1e6 / (515.0 / 3.0)),
                constraint: Some(1000.0 / 7.0),
            },
        )]),
        critical_paths: vec![CriticalPath {
            from: "posedge clk".to_owned(),
            to: "negedge clk".to_owned(),
            slack_ns: Some(-0.1 - 0.2),
            path: vec![PathSegment {
                segment_type: SegmentType::ClkSkew,
                delay: 0.1 + 0.2,
                from: pin("launch", Some([3, 4])),
                to: pin("q$next_cycle0", None),
                net: None,
                sources: None,
            }],
        }],
        clock_pairs: Some(vec![
            ClockPair {
                launch: "clk".to_owned(),
                capture: "clk".to_owned(),
                constraint_mhz: 1000.0 / 7.0,
                setup: Some(check(-1.0 / 3.0)),
                hold: Some(check(-77.9 / 7.0)),
            },
            ClockPair {
                launch: "clk".to_owned(),
                capture: "vclk".to_owned(),
                constraint_mhz: 500.0,
                setup: None,
                hold: Some(check(-2.0 / 3.0)),
            },
        ]),
        diagnostics: Some(vec![Diagnostic {
            severity: Severity::Warning,
            code: "D0110".to_owned(),
            message: "timing exception has no usable objects".to_owned(),
            location: Some(SourceLocation {
                file: "SDC".to_owned(),
                line: 4,
                column: 1,
            }),
        }]),
    };

    let written = serde_json::to_string(&report).unwrap();

    assert_eq!(serde_json::from_str::<PnrReport>(&written).unwrap(), report);
}

#[test]
fn typescript_marks_the_values_that_a_report_can_lack() {
    let config = Config::new();
    assert_eq!(
        CriticalPath::decl(&config),
        "type CriticalPath = { from: string, to: string, slack_ns?: number, path: Array<PathSegment>, };"
    );
    assert!(PnrReport::decl(&config).contains("clock_pairs?: Array<ClockPair>"));
    assert!(PathSegment::decl(&config).contains("type: SegmentType"));
    assert!(SegmentType::decl(&config).contains(r#""clk-to-q""#));
}
