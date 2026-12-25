//! Shared reporting helpers for placement algorithms.

use std::io::Write;

use crate::context::Context;
use crate::metrics::wirelength::net_hpwl;
use crate::metrics::{total_hpwl, total_line_estimate};
use crate::netlist::CellId;

pub fn report_post_legalization(ctx: &Context) {
    log::info!(
        "Post-legalization: HPWL={:.0}, line={:.0}",
        total_hpwl(ctx),
        total_line_estimate(ctx)
    );
}

/// Print the highest-HPWL nets and how concentrated the total HPWL is.
pub fn report_top_net_hpwl(ctx: &Context, top_n: usize) {
    let mut nets: Vec<(f64, usize)> = ctx
        .design
        .iter_alive_nets()
        .filter(|(_, net)| net.driver().is_some() && net.num_users() > 0)
        .map(|(id, net)| (net_hpwl(ctx, id), net.num_users()))
        .collect();
    nets.sort_by(|a, b| b.0.total_cmp(&a.0));
    let total: f64 = nets.iter().map(|(hpwl, _)| hpwl).sum();
    log::info!("Per-net HPWL: {} nets, total={total:.0}", nets.len());
    for (i, (hpwl, fanout)) in nets.iter().take(top_n).enumerate() {
        let percent = if total > 0.0 {
            hpwl / total * 100.0
        } else {
            0.0
        };
        log::info!("  #{i}: hpwl={hpwl:.0} fanout={fanout} ({percent:.1}%)");
    }
    let mut cumulative = 0.0;
    let past_half = nets.iter().position(|(hpwl, _)| {
        cumulative += hpwl;
        cumulative > total * 0.5
    });
    if let Some(i) = past_half {
        log::info!(
            "  50% of HPWL from top {} nets (of {})",
            i + 1,
            nets.len()
        );
    }
}

/// Dump each cell's continuous and legal position to the CSV path that `env_var`
/// names. Unset means no dump.
pub fn dump_position_csv_from_env(
    ctx: &Context,
    env_var: &str,
    cells: &[CellId],
    continuous_x: &[f64],
    continuous_y: &[f64],
) -> std::io::Result<()> {
    let Some(path) = crate::env::var::<String>(env_var) else {
        return Ok(());
    };
    let mut file = std::fs::File::create(&path)?;
    writeln!(file, "idx,cont_x,cont_y,legal_x,legal_y,disp")?;
    for (i, &cell) in cells.iter().enumerate() {
        let (x, y) = (continuous_x[i], continuous_y[i]);
        let (legal_x, legal_y) = ctx.design.cell(cell).bel.map_or((x, y), |bel| {
            let loc = ctx.chipdb.bel_loc(bel);
            (f64::from(loc.x), f64::from(loc.y))
        });
        let displacement = ((legal_x - x).powi(2) + (legal_y - y).powi(2)).sqrt();
        writeln!(
            file,
            "{i},{x:.3},{y:.3},{legal_x:.0},{legal_y:.0},{displacement:.3}"
        )?;
    }
    log::info!("Dumped {} cell positions to {path}", cells.len());
    Ok(())
}
