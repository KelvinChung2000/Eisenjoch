//! The one place that decides where diagnostics go.

use std::io::Write;

/// Sends every `log` message to stderr as plain text, from `info` up unless `RUST_LOG`
/// says otherwise. A logger that the host program installed first stays in place.
pub fn to_stderr() {
    let env = env_logger::Env::default().default_filter_or("info");
    let installed = env_logger::Builder::from_env(env)
        .format(|out, record| writeln!(out, "{}", record.args()))
        .try_init();
    if installed.is_err() {
        log::debug!("Another logger is already installed.");
    }
}
