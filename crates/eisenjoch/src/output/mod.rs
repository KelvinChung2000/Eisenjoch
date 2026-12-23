//! The files a place-and-route run writes: FASM features, nextpnr's JSON report,
//! and the routed design in nextpnr's `write_json` form.

pub mod fasm;
pub mod fasmpp;
pub mod report_json;
pub mod routed_json;
