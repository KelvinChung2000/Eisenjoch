use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::PlacerError;
use crate::solver::{Solver, SparseSystemBuilder};
use log::debug;

use super::config::PlacerHeapCfg;
use super::state::{CongestionTarget, HeapState};

#[derive(Clone, Copy)]
enum Pin {
    Movable(usize),
    Fixed { x: f64, y: f64 },
}

struct NetTopology {
    fanout: f64,
    pins: Vec<Pin>,
}

#[derive(Clone, Copy)]
struct Span {
    lo: f64,
    hi: f64,
}

impl Span {
    fn clamp(&self, value: f64) -> f64 {
        value.clamp(self.lo, self.hi)
    }
}

struct AxisSolve<'a> {
    cfg: &'a PlacerHeapCfg,
    nets: &'a [NetTopology],
    rows: &'a [usize],
    row_of: &'a [Option<usize>],
    legal: &'a [f64],
    bounds: &'a [Span],
    anchor_weight: f64,
    congestion: Option<&'a [CongestionTarget]>,
    yaxis: bool,
}

impl AxisSolve<'_> {
    fn pin_pos(&self, pin: Pin, positions: &[f64]) -> f64 {
        match pin {
            Pin::Movable(i) => positions[i],
            Pin::Fixed { x, y } => {
                if self.yaxis {
                    y
                } else {
                    x
                }
            }
        }
    }

    fn row(&self, pin: Pin) -> Option<usize> {
        match pin {
            Pin::Movable(i) => Some(
                self.row_of[i].expect("a movable pin of a retained net must have a solver row"),
            ),
            Pin::Fixed { .. } => None,
        }
    }

    fn run(&self, positions: &mut [f64]) -> usize {
        let mut values = vec![0.0f64; self.rows.len()];
        let mut cg_iters = 0usize;
        for _ in 0..self.cfg.solve_passes {
            let mut sys = SparseSystemBuilder::new(self.rows.len());
            for net in self.nets {
                self.stamp_net(net, positions, &mut sys);
            }
            self.stamp_displacement(positions, &mut sys);
            for (row, &cell) in self.rows.iter().enumerate() {
                values[row] = positions[cell];
            }
            cg_iters += sys.solve(
                &mut values,
                self.cfg.solver_tolerance,
                self.cfg.max_solver_iters,
            );
            assert!(
                values.iter().all(|v| v.is_finite()),
                "the analytical solve returned a non-finite position, so the system is singular"
            );
            for (row, &cell) in self.rows.iter().enumerate() {
                positions[cell] = self.bounds[cell].clamp(values[row]);
            }
        }
        cg_iters
    }

    fn stamp_net(&self, net: &NetTopology, positions: &[f64], sys: &mut SparseSystemBuilder) {
        let (mut lb, mut ub) = (0usize, 0usize);
        for (i, &pin) in net.pins.iter().enumerate() {
            let pos = self.pin_pos(pin, positions);
            if pos < self.pin_pos(net.pins[lb], positions) {
                lb = i;
            }
            if pos > self.pin_pos(net.pins[ub], positions) {
                ub = i;
            }
        }
        for (i, &pin) in net.pins.iter().enumerate() {
            let this_pos = self.pin_pos(pin, positions);
            for bound in [lb, ub] {
                if bound == i {
                    continue;
                }
                let other = net.pins[bound];
                let other_pos = self.pin_pos(other, positions);
                let weight = 1.0 / (net.fanout * (other_pos - this_pos).abs().max(1.0));
                match (self.row(pin), self.row(other)) {
                    (Some(a), Some(b)) => sys.add_connection(a, b, weight),
                    (Some(a), None) => sys.add_anchor(a, other_pos, weight),
                    (None, Some(b)) => sys.add_anchor(b, this_pos, weight),
                    (None, None) => {}
                }
            }
        }
    }

    fn stamp_displacement(&self, positions: &[f64], sys: &mut SparseSystemBuilder) {
        if self.anchor_weight > 0.0 {
            for (row, &cell) in self.rows.iter().enumerate() {
                let legal = self.legal[cell];
                let weight = self.anchor_weight / (legal - positions[cell]).abs().max(1.0);
                sys.add_anchor(row, legal, weight);
            }
        }
        if let Some(targets) = self.congestion {
            for (row, &cell) in self.rows.iter().enumerate() {
                let target = &targets[cell];
                if target.weight > 0.0 {
                    sys.add_anchor(
                        row,
                        if self.yaxis { target.y } else { target.x },
                        target.weight,
                    );
                }
            }
        }
    }
}

fn solver_rows(nets: &[NetTopology], n: usize) -> (Vec<usize>, Vec<Option<usize>>) {
    let mut row_of = vec![None; n];
    let mut rows = Vec::new();
    for net in nets {
        for &pin in &net.pins {
            if let Pin::Movable(i) = pin {
                if row_of[i].is_none() {
                    row_of[i] = Some(rows.len());
                    rows.push(i);
                }
            }
        }
    }
    (rows, row_of)
}

impl HeapState {
    pub(super) fn solve_analytical(&mut self, ctx: &Context) -> Result<(), PlacerError> {
        let n = self.movable_cells.len();
        if n == 0 {
            return Ok(());
        }

        let nets = self.collect_topology(ctx);
        let (rows, row_of) = solver_rows(&nets, n);
        if rows.is_empty() {
            return Ok(());
        }
        let (x_bounds, y_bounds) = self.axis_bounds(ctx);

        let Self {
            cfg,
            cell_x,
            cell_y,
            legal_x,
            legal_y,
            congestion_targets,
            alpha,
            ..
        } = self;
        let cfg = &*cfg;
        let anchor_weight = *alpha;
        let congestion = congestion_targets.as_deref();
        let solve_x = AxisSolve {
            cfg,
            nets: &nets,
            rows: &rows,
            row_of: &row_of,
            legal: legal_x,
            bounds: &x_bounds,
            anchor_weight,
            congestion,
            yaxis: false,
        };
        let solve_y = AxisSolve {
            cfg,
            nets: &nets,
            rows: &rows,
            row_of: &row_of,
            legal: legal_y,
            bounds: &y_bounds,
            anchor_weight,
            congestion,
            yaxis: true,
        };
        let (iters_x, iters_y) = rayon::join(|| solve_x.run(cell_x), || solve_y.run(cell_y));

        debug!("HeAP: analytical solve: CG iters x={iters_x}, y={iters_y}");
        Ok(())
    }

    fn pin_for(&self, ctx: &Context, cell_idx: CellId) -> Option<Pin> {
        match self.cell_to_idx.get(&cell_idx) {
            Some(&i) => Some(Pin::Movable(i)),
            None => ctx.cell(cell_idx).bel().map(|bel| {
                let loc = bel.loc();
                Pin::Fixed {
                    x: loc.x as f64,
                    y: loc.y as f64,
                }
            }),
        }
    }

    fn collect_topology(&self, ctx: &Context) -> Vec<NetTopology> {
        let net_filter = crate::placer::analytic::NetFilter::from_env();
        let mut nets = Vec::new();
        for (net_id, net) in ctx.design.iter_alive_nets() {
            let Some(driver) = net.driver() else {
                continue;
            };
            if net.users().is_empty() {
                continue;
            }
            if net_filter.should_skip(ctx, net_id) {
                continue;
            }
            let mut pins = Vec::with_capacity(net.users().len() + 1);
            if let Some(pin) = self.pin_for(ctx, driver.cell) {
                pins.push(pin);
            }
            let mut fanout = 0usize;
            for user in net.users() {
                if !user.is_connected() {
                    continue;
                }
                fanout += 1;
                if let Some(pin) = self.pin_for(ctx, user.cell) {
                    pins.push(pin);
                }
            }
            if pins.len() < 2 || fanout == 0 {
                continue;
            }
            nets.push(NetTopology {
                fanout: fanout as f64,
                pins,
            });
        }
        nets
    }

    fn axis_bounds(&self, ctx: &Context) -> (Vec<Span>, Vec<Span>) {
        let n = self.movable_cells.len();
        let mut xs = vec![
            Span {
                lo: 0.0,
                hi: (self.grid_w - 1) as f64
            };
            n
        ];
        let mut ys = vec![
            Span {
                lo: 0.0,
                hi: (self.grid_h - 1) as f64
            };
            n
        ];
        for (i, region) in self.cell_region.iter().enumerate() {
            let Some(region_idx) = region else { continue };
            let Some(bbox) = ctx.design.region(*region_idx).bounding_box() else {
                continue;
            };
            xs[i] = Span {
                lo: bbox.x0 as f64,
                hi: bbox.x1 as f64,
            };
            ys[i] = Span {
                lo: bbox.y0 as f64,
                hi: bbox.y1 as f64,
            };
        }
        (xs, ys)
    }
}
