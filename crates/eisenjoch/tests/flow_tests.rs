mod common;

use std::path::{Path, PathBuf};

use common::{fixture, fixture_text, repo_file};

use eisenjoch::flow::{run, FlowError, FlowOptions};
use eisenjoch::live::{Cancelled, Live};
use eisenjoch::output::fasm::FasmError;
use rstest::rstest;

fn blinky() -> PathBuf {
    repo_file("demo/blinky.json")
}

fn flow(
    options: &FlowOptions,
    live: Option<std::sync::Arc<Live>>,
) -> (Result<(), FlowError>, Vec<String>) {
    let mut lines = Vec::new();
    let result = run(options, live, &mut |line| lines.push(line.to_owned())).map(|_| ());
    (result, lines)
}

#[test]
fn a_missing_chipdb_is_named() {
    let options = FlowOptions::new("/nonexistent/chipdb.bin", blinky());
    let (result, _) = flow(&options, None);
    assert!(
        matches!(&result, Err(FlowError::Chipdb { path, .. }) if path == Path::new("/nonexistent/chipdb.bin")),
        "{result:?}"
    );
}

#[rstest]
#[case::missing("/nonexistent/design.json")]
#[case::not_a_netlist(env!("CARGO_MANIFEST_DIR"))]
fn an_unreadable_netlist_is_named(#[case] netlist: &str) {
    let options = FlowOptions::new(fixture("example.bin"), netlist);
    let (result, _) = flow(&options, None);
    assert!(
        matches!(&result, Err(FlowError::Netlist { path, .. }) if path == Path::new(netlist)),
        "{result:?}"
    );
}

#[test]
fn a_cancelled_flow_stops_before_packing() {
    let live = Live::new();
    live.cancel();
    let options = FlowOptions::new(fixture("example.bin"), blinky());
    let (result, lines) = flow(&options, Some(live.clone()));
    assert!(
        matches!(result, Err(FlowError::Cancelled(Cancelled))),
        "{result:?}"
    );
    assert!(lines.is_empty());
    assert!(live.latest().is_none());
}

#[test]
fn a_chipdb_without_fasm_names_stops_a_flow_that_writes_fasm() {
    let mut options = FlowOptions::new(fixture("example.bin"), blinky());
    options.fasm = Some("design.fasm".into());
    let (result, lines) = flow(&options, None);
    assert!(
        matches!(
            result,
            Err(FlowError::Fasm(FasmError::NoFasmSection { .. }))
        ),
        "{result:?}"
    );
    assert!(lines.is_empty());
}

#[rstest]
#[case(0.0)]
#[case(-12.0)]
#[case(f64::NAN)]
fn a_clock_target_must_be_positive_and_finite(#[case] mhz: f64) {
    let live = Live::new();
    let mut options = FlowOptions::new(fixture("example.bin"), blinky());
    options.freq_mhz = Some(mhz);
    let (result, lines) = flow(&options, Some(live.clone()));
    assert!(matches!(result, Err(FlowError::Frequency(_))), "{result:?}");
    assert_eq!(lines, ["Packing"]);
    assert_eq!(live.latest().unwrap().frame.phase, "pack");
}

#[test]
fn a_pcf_frequency_clocks_the_flow_without_a_default() {
    let report = tempfile::NamedTempFile::new().expect("temp file");
    let mut options = FlowOptions::new(fixture("fabulous.bin"), fixture("fabulous_two_flops.json"));
    options.pcf = Some(fixture("fabulous_two_flops.pcf"));
    options.report = Some(report.path().to_path_buf());
    let summary = run(&options, None, &mut |_| {}).expect("flow");
    assert_eq!(summary.clocks, ["clk_i"]);
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(report.path()).expect("report"))
            .expect("JSON");
    assert_eq!(report["fmax"]["clk_i"]["constraint"], 25.0);
}

fn two_flops_with_sdc(sdc: &tempfile::NamedTempFile) -> FlowOptions {
    let mut options = FlowOptions::new(fixture("fabulous.bin"), fixture("fabulous_two_flops.json"));
    options.pcf = Some(fixture("fabulous_two_flops.pcf"));
    options.sdc = Some(sdc.path().to_path_buf());
    options
}

fn sdc_file(text: &str) -> tempfile::NamedTempFile {
    let file = tempfile::NamedTempFile::new().expect("temp file");
    std::fs::write(file.path(), text).expect("SDC");
    file
}

#[test]
fn an_sdc_clocks_a_flow_that_also_optimises_the_placement() {
    let sdc = sdc_file("create_clock -name sys -period 50 [get_pins {clk_buf/CLK}]\n");
    let report = tempfile::NamedTempFile::new().expect("temp file");
    let mut options = two_flops_with_sdc(&sdc);
    options.pcf = None;
    options.report = Some(report.path().to_path_buf());
    let (result, lines) = flow(&options, None);
    result.expect("flow");
    assert!(
        lines
            .iter()
            .any(|line| line == "Optimising the placed design"),
        "{lines:?}"
    );
    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(report.path()).expect("report"))
            .expect("JSON");
    assert_eq!(report["fmax"]["sys"]["constraint"], 20.0, "{report}");
}

#[test]
fn a_rejected_sdc_is_named() {
    let sdc = sdc_file("create_clock -name sys -period 50 [get_ports {no_such_port}]\n");
    let (result, _) = flow(&two_flops_with_sdc(&sdc), None);
    assert!(
        matches!(&result, Err(FlowError::Sdc { path, .. }) if path == sdc.path()),
        "{result:?}"
    );
}

#[test]
fn a_clock_target_beside_an_sdc_is_refused() {
    let sdc = sdc_file("");
    let mut options = two_flops_with_sdc(&sdc);
    options.freq_mhz = Some(25.0);
    let (result, lines) = flow(&options, None);
    assert!(
        matches!(&result, Err(FlowError::ClocksDefinedTwice(path)) if path == sdc.path()),
        "{result:?}"
    );
    assert!(lines.is_empty());
}

fn plug_period_ns(max_ns: f64) -> f64 {
    let dir = tempfile::tempdir().expect("temp dir");
    let pcf =
        fixture_text("fabulous_plug.pcf").replace("I:O:1.0:2.0", &format!("I:O:1.0:{max_ns}"));
    let pcf_path = dir.path().join("plug.pcf");
    std::fs::write(&pcf_path, pcf).expect("write PCF");
    let mut options = FlowOptions::new(fixture("fabulous.bin"), fixture("fabulous_plug.json"));
    options.pcf = Some(pcf_path);
    options.timing_driven = false;
    options.fasm = Some(dir.path().join("plug.fasm"));
    options.report = Some(dir.path().join("report.json"));
    run(&options, None, &mut |_| {}).expect("flow");
    let report: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.path().join("report.json")).expect("report"),
    )
    .expect("JSON");
    1000.0
        / report["fmax"]["clk_i"]["achieved"]
            .as_f64()
            .expect("achieved Fmax")
}

#[test]
fn a_region_plug_arc_delay_lengthens_the_clock_period() {
    let (short, long) = (plug_period_ns(2.0), plug_period_ns(5.0));
    assert!(
        (long - short - 3.0).abs() < 1e-3,
        "periods {short} ns and {long} ns"
    );
}

#[test]
fn a_premapped_lc_netlist_keeps_its_belmap_parameters_in_the_fasm() {
    let dir = tempfile::tempdir().expect("temp dir");
    let fasm = dir.path().join("lc.fasm");
    let mut options = FlowOptions::new(
        fixture("fabulous.bin"),
        fixture("fabulous_premapped_lc.json"),
    );
    options.pcf = Some(fixture("fabulous_premapped_lc.pcf"));
    options.fasm = Some(fasm.clone());
    let summary = run(&options, None, &mut |_| {}).expect("flow");
    assert_eq!(summary.clocks, ["clk_i"]);
    let fasm = std::fs::read_to_string(fasm).expect("FASM");
    let lc_features: std::collections::BTreeSet<&str> = fasm
        .lines()
        .filter_map(|line| line.split_once('.')?.1.split_once('.'))
        .filter(|(bel, _)| bel.len() == 1)
        .map(|(_, feature)| feature)
        .collect();
    let belmap_features: std::collections::BTreeSet<&str> = [
        "FF",
        "INIT[15:0] = 16'b1010101010101010",
        "INIT[15:0] = 16'b101010101010101",
    ]
    .into();
    assert!(
        belmap_features.is_subset(&lc_features),
        "{belmap_features:?} in {lc_features:?}"
    );
}

#[rstest]
#[case::met(25.0, false, true)]
#[case::failing(100_000.0, false, false)]
#[case::failing_but_allowed(100_000.0, true, true)]
fn a_design_that_fails_timing_fails_the_flow_and_gets_no_fasm(
    #[case] mhz: f64,
    #[case] allow_timing_failure: bool,
    #[case] accepted: bool,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut options = FlowOptions::new(fixture("fabulous.bin"), fixture("fabulous_two_flops.json"));
    options.freq_mhz = Some(mhz);
    options.allow_timing_failure = allow_timing_failure;
    options.fasm = Some(dir.path().join("design.fasm"));
    options.report = Some(dir.path().join("report.json"));
    options.routed = Some(dir.path().join("routed.json"));
    let (result, _) = flow(&options, None);
    if accepted {
        result.expect("flow");
    } else {
        assert!(
            matches!(result, Err(FlowError::TimingFailed(_))),
            "{result:?}"
        );
    }
    assert_eq!(dir.path().join("design.fasm").exists(), accepted);
    assert!(dir.path().join("report.json").exists());
    assert!(dir.path().join("routed.json").exists());
}
