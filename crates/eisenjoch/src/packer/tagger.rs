//! Checks whether two cells may be packed together, from the chipdb's shared
//! wires and BEL counts and the current cluster.

use rustc_hash::FxHashMap;

use crate::context::Context;
use crate::netlist::{CellId, NetId};

/// A cell port on a wire that several BEL pins of `tile_type` share.
struct SharedWireUse {
    wire: i32,
    tile_type: i32,
    net: NetId,
    inverted: bool,
}

struct CellTags {
    compatible_tile_types: Vec<i32>,
    shared_wires: Vec<SharedWireUse>,
}

impl CellTags {
    fn of(ctx: &Context, cell: CellId) -> Self {
        let chipdb = ctx.chipdb();
        let compatible_tile_types =
            chipdb.compatible_tile_types_for_bel_type(ctx.cell(cell).cell_type());
        let mut shared_wires = Vec::new();
        for &tile_type in &compatible_tile_types {
            for (wire, bel_pins) in chipdb.shared_wires_in_tile_type(tile_type) {
                let pins = bel_pins
                    .into_iter()
                    .filter_map(|(_, pin)| chipdb.constid_str(pin));
                for pin in pins {
                    if let Some(net) = ctx.design.cell(cell).port_net(ctx.id(pin)) {
                        shared_wires.push(SharedWireUse {
                            wire,
                            tile_type,
                            net,
                            inverted: is_inverted(ctx, cell, pin),
                        });
                    }
                }
            }
        }
        Self {
            compatible_tile_types,
            shared_wires,
        }
    }
}

fn is_inverted(ctx: &Context, cell: CellId, pin: &str) -> bool {
    ctx.design
        .cell(cell)
        .params
        .get(&ctx.id(&format!("NEG_{pin}")))
        .and_then(|value| value.as_int())
        .is_some_and(|value| value != 0)
}

/// `base` and the members of its cluster in the same tile.
fn members_in_tile_of(ctx: &Context, base: CellId) -> impl Iterator<Item = CellId> + '_ {
    let tile_of = |cell: CellId| {
        let offset = ctx.cluster_offset(cell);
        (offset.x, offset.y)
    };
    let cluster = ctx
        .design
        .cell(base)
        .cluster
        .and_then(|root| ctx.design.clusters.get(&root));
    let others = cluster
        .into_iter()
        .flat_map(|cluster| cluster.members.iter().copied())
        .filter(move |&member| member != base && tile_of(member) == tile_of(base));
    std::iter::once(base).chain(others)
}

pub struct CellTagger {
    tags: FxHashMap<CellId, CellTags>,
}

impl CellTagger {
    /// Reads the constraints of every cell alive now.
    pub fn new(ctx: &Context) -> Self {
        let tags = ctx
            .design
            .iter_alive_cells()
            .map(|(cell, _)| (cell, CellTags::of(ctx, cell)))
            .collect();
        Self { tags }
    }

    /// Whether `new` may join the cluster of `base`: the wires it shares with each member in the
    /// tile of `base` agree, and a tile has a BEL left for `new`. Every member and `new` must be
    /// alive when [`Self::new`] ran.
    pub fn may_pack(&self, ctx: &Context, base: CellId, new: CellId) -> bool {
        members_in_tile_of(ctx, base).all(|member| self.shared_wires_agree(member, new))
            && self.tile_has_room(ctx, base, new)
    }

    /// Cells sharing a wire must drive the same net with the same inversion.
    fn shared_wires_agree(&self, base: CellId, new: CellId) -> bool {
        self.tags[&new].shared_wires.iter().all(|new| {
            self.tags[&base]
                .shared_wires
                .iter()
                .filter(|base| (base.wire, base.tile_type) == (new.wire, new.tile_type))
                .all(|base| (base.net, base.inverted) == (new.net, new.inverted))
        })
    }

    /// Always true for a cell type without a BEL, which no tile limits.
    fn tile_has_room(&self, ctx: &Context, base: CellId, new: CellId) -> bool {
        let new_cell = ctx.cell(new);
        let has_type_of_new =
            |cell: CellId| ctx.design.cell(cell).cell_type == new_cell.cell_type_id();
        let root = ctx.design.cell(base).cluster.unwrap_or(base);
        let same_type_in_cluster = match ctx.design.clusters.get(&root) {
            Some(cluster) => cluster
                .members
                .iter()
                .filter(|&&member| has_type_of_new(member))
                .count(),
            None => usize::from(has_type_of_new(root)),
        };
        self.tags[&new]
            .compatible_tile_types
            .iter()
            .map(|&tile_type| {
                ctx.chipdb()
                    .bel_count_in_tile_type(tile_type, new_cell.cell_type())
            })
            .max()
            .is_none_or(|bels| same_type_in_cluster < bels)
    }
}
