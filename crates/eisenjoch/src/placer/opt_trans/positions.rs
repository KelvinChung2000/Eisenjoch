//! Cell positions during the descent, and how pins follow them.

use rustc_hash::FxHashMap;

use super::network::Tile;
use crate::context::Context;
use crate::netlist::CellId;

/// Cell positions in tile coordinates, indexed by movable cell.
#[derive(Clone)]
pub(super) struct Positions {
    pub(super) x: Vec<f64>,
    pub(super) y: Vec<f64>,
}

impl Positions {
    pub(super) fn len(&self) -> usize {
        self.x.len()
    }

    pub(super) fn tile(&self, cell_idx: usize) -> Tile {
        (
            self.x[cell_idx].round() as i32,
            self.y[cell_idx].round() as i32,
        )
    }

    pub(super) fn set_tile(&mut self, cell_idx: usize, (x, y): Tile) {
        self.x[cell_idx] = f64::from(x);
        self.y[cell_idx] = f64::from(y);
    }

    /// Mean Manhattan distance per cell to another set of positions.
    pub(super) fn mean_displacement(&self, other: &Self) -> f64 {
        let mut sum = 0.0f64;
        for i in 0..self.len() {
            sum += (self.x[i] - other.x[i]).abs();
            sum += (self.y[i] - other.y[i]).abs();
        }
        sum / self.len() as f64
    }
}

/// Width and height of the box around `points`; zero for no points.
pub(super) fn bounding_extent(points: impl IntoIterator<Item = (f64, f64)>) -> (f64, f64) {
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for (x, y) in points {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }
    ((max_x - min_x).max(0.0), (max_y - min_y).max(0.0))
}

/// Where a pin's position comes from, fixed while the sweeps move cells.
#[derive(Clone, Copy, Debug)]
pub(super) enum PinSource {
    /// Follows a movable cell, offset by the cluster constraint for a child pin,
    /// so wirelength on a child's nets moves its root.
    Movable { cell: usize, offset: (f64, f64) },
    /// Bound to a BEL the sweeps do not move.
    Fixed { x: f64, y: f64 },
}

impl PinSource {
    /// `None` for a cell that neither moves nor sits on a BEL.
    pub(super) fn find(
        ctx: &Context,
        cell_id: CellId,
        cell_to_idx: &FxHashMap<CellId, usize>,
    ) -> Option<Self> {
        if let Some(&cell) = cell_to_idx.get(&cell_id) {
            return Some(Self::Movable {
                cell,
                offset: (0.0, 0.0),
            });
        }
        let cell = ctx.design.cell(cell_id);
        if let Some(root_id) = cell.cluster.filter(|&root_id| root_id != cell_id) {
            if let Some(&root) = cell_to_idx.get(&root_id) {
                return Some(Self::Movable {
                    cell: root,
                    offset: (f64::from(cell.constr_x), f64::from(cell.constr_y)),
                });
            }
            if let Some(root_bel) = ctx.design.cell(root_id).bel {
                let loc = ctx.bel(root_bel).loc();
                return Some(Self::Fixed {
                    x: f64::from(loc.x + cell.constr_x),
                    y: f64::from(loc.y + cell.constr_y),
                });
            }
        }
        ctx.cell_loc(cell_id).map(|loc| Self::Fixed {
            x: f64::from(loc.x),
            y: f64::from(loc.y),
        })
    }

    pub(super) fn of(
        ctx: &Context,
        cell_id: CellId,
        cell_to_idx: &FxHashMap<CellId, usize>,
    ) -> Self {
        Self::find(ctx, cell_id, cell_to_idx).unwrap_or_else(|| {
            panic!(
                "cell {} is neither movable, a placed cluster child, nor bound to a BEL. \
                 Bind it to a BEL before the descent.",
                ctx.name_of(ctx.design.cell(cell_id).name),
            )
        })
    }

    /// The movable cell that carries this pin.
    pub(super) fn cell(&self) -> Option<usize> {
        match *self {
            Self::Movable { cell, .. } => Some(cell),
            Self::Fixed { .. } => None,
        }
    }

    pub(super) fn cluster_offset(&self) -> Option<(f64, f64)> {
        match *self {
            Self::Movable { offset, .. } if offset != (0.0, 0.0) => Some(offset),
            _ => None,
        }
    }

    #[inline]
    pub(super) fn position(&self, positions: &Positions) -> (f64, f64) {
        match *self {
            Self::Movable { cell, offset } => {
                (positions.x[cell] + offset.0, positions.y[cell] + offset.1)
            }
            Self::Fixed { x, y } => (x, y),
        }
    }
}
