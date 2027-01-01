use crate::chipdb::ArcFilter;
use crate::context::{Context, Net};
use crate::netlist::{CellId, NetId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoundingBox {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl ArcFilter for BoundingBox {
    #[inline]
    fn admits_tile(&self, (x, y): (i32, i32)) -> bool {
        self.contains(x, y)
    }
}

impl BoundingBox {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }

    pub fn covers(&self, inner: &Self) -> bool {
        self.contains(inner.x0, inner.y0) && self.contains(inner.x1, inner.y1)
    }

    /// The box around the placed cells of `cells`. `None` when none is placed.
    pub(super) fn around(ctx: &Context, cells: impl Iterator<Item = CellId>) -> Option<Self> {
        cells
            .filter_map(|cell| ctx.cell_loc(cell))
            .map(|loc| Self {
                x0: loc.x,
                y0: loc.y,
                x1: loc.x,
                y1: loc.y,
            })
            .reduce(|a, b| Self {
                x0: a.x0.min(b.x0),
                y0: a.y0.min(b.y0),
                x1: a.x1.max(b.x1),
                y1: a.y1.max(b.y1),
            })
    }
}

/// The driver cell of a net, then the cell of each connected user.
pub(super) fn pin_cells<'a>(net: &Net<'a>) -> impl Iterator<Item = CellId> + 'a {
    net.driver()
        .into_iter()
        .chain(net.connected_users())
        .map(|pin| pin.cell)
}

/// The box around a net's placed cells, grown by `margin` tiles and clamped to
/// the grid; the whole grid when no cell is placed.
pub fn compute_bbox(ctx: &Context, net: NetId, margin: i32) -> BoundingBox {
    let grid = BoundingBox {
        x0: 0,
        y0: 0,
        x1: ctx.chipdb().width() - 1,
        y1: ctx.chipdb().height() - 1,
    };
    BoundingBox::around(ctx, pin_cells(&ctx.net(net))).map_or(grid, |cells| BoundingBox {
        x0: (cells.x0 - margin).max(grid.x0),
        y0: (cells.y0 - margin).max(grid.y0),
        x1: (cells.x1 + margin).min(grid.x1),
        y1: (cells.y1 + margin).min(grid.y1),
    })
}
