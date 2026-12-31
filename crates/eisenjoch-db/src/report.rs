//! The report of a place-and-route run, in the JSON schema of nextpnr's `--report`. Eisenjoch adds
//! `clock_pairs`, `diagnostics` and the `slack_ns` of a path, which are `None` in a report without them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
#[cfg(feature = "ts-rs")]
use ts_rs::TS;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(optional_fields))]
pub struct PnrReport {
    /// By BEL type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub utilization: Option<BTreeMap<String, Utilization>>,
    /// By clock. A clock that no setup path limits has no entry.
    pub fmax: BTreeMap<String, ClockFmax>,
    pub critical_paths: Vec<CriticalPath>,
    /// Every pair of a launch and a capture clock with a setup or hold check. The checks inside one
    /// clock are the pair of that clock with itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clock_pairs: Option<Vec<ClockPair>>,
    /// What the timing analysis says about the constraints and the netlist, such as a constraint it
    /// ignores.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Vec<Diagnostic>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(optional_fields))]
pub struct Diagnostic {
    pub severity: Severity,
    /// The code of RustSTA, such as `D0110`.
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<SourceLocation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS))]
#[serde(rename_all = "kebab-case")]
pub enum Severity {
    Note,
    Warning,
    Error,
}

/// `file` is `SDC` for the constraints that the user gave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS))]
pub struct SourceLocation {
    pub file: String,
    /// Counted from 1, as `column` is.
    pub line: u32,
    pub column: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS))]
pub struct Utilization {
    pub used: usize,
    pub available: usize,
}

/// Frequencies in MHz.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(optional_fields))]
pub struct ClockFmax {
    /// `None` where nextpnr writes `null` for an infinite frequency.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub achieved: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub constraint: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(optional_fields))]
pub struct ClockPair {
    pub launch: String,
    pub capture: String,
    /// The target frequency of the capture clock.
    pub constraint_mhz: f64,
    /// `None` when the pair has no setup check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setup: Option<CheckSummary>,
    /// `None` when the pair has no hold check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold: Option<CheckSummary>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS))]
pub struct CheckSummary {
    /// The worst slack, which is positive when every endpoint meets its check.
    pub wns_ns: f64,
    /// The sum of the negative slack of the endpoints.
    pub tns_ns: f64,
    /// The checked endpoints.
    pub endpoints: usize,
    pub failing_endpoints: usize,
}

/// A setup path from one clock event to another, such as `posedge clk`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(optional_fields))]
pub struct CriticalPath {
    pub from: String,
    pub to: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slack_ns: Option<f64>,
    pub path: Vec<PathSegment>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(optional_fields))]
pub struct PathSegment {
    #[serde(rename = "type")]
    pub segment_type: SegmentType,
    /// In ns.
    pub delay: f64,
    pub from: PathEndpoint,
    pub to: PathEndpoint,
    /// On a [`SegmentType::Routing`] segment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub net: Option<String>,
    /// The source locations of `net`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sources: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS))]
#[serde(rename_all = "kebab-case")]
pub enum SegmentType {
    ClkToClk,
    ClkSkew,
    ClkToQ,
    Source,
    Logic,
    Routing,
    Setup,
    Hold,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ts-rs", derive(TS), ts(optional_fields))]
pub struct PathEndpoint {
    pub cell: String,
    pub port: String,
    /// The x and y of the tile. `None` for a point that is no placed cell.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loc: Option<[i32; 2]>,
}
