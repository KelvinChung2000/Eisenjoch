//! Resource sharing on a multi-context FABulous fabric. The chipdb holds one
//! copy of each physical BEL per configuration context, at `z + k*n` for
//! context `k` and `n` BELs per context. A modulo schedule with initiation
//! interval II runs contexts `k` and `(k + j*II) mod C` on the same hardware,
//! so a cell on one copy excludes cells from those copies.

use std::collections::BTreeMap;
use std::num::NonZeroU32;

use rustc_hash::FxHashMap;

use super::Context;
use crate::chipdb::BelId;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ContextLayoutError {
    #[error(
        "minII {min_ii} exceeds the {contexts} configuration contexts of the fabric. \
         Pass a minII of at most {contexts}, or use a chipdb with more contexts"
    )]
    MinIiTooLarge { min_ii: u32, contexts: u32 },
    #[error(
        "tile {tile} has {bels} context BELs, not a multiple of its {contexts} contexts. \
         Regenerate the chipdb with the FABulous generator"
    )]
    UnevenTile {
        tile: String,
        bels: usize,
        contexts: u32,
    },
    #[error(
        "BELs {bel} and {peer} claim one physical BEL but differ in type or share a context. \
         Regenerate the chipdb with the FABulous generator"
    )]
    MismatchedCopy { bel: String, peer: String },
    #[error(
        "the chipdb has {contexts} contexts but a real BEL count of 0, so no default minII \
         exists. Pass --min-ii, or regenerate the chipdb with the FABulous generator"
    )]
    NoRealBels { contexts: u32 },
}

/// For each context BEL, the copies of its physical BEL that share hardware
/// with it under the chosen minII.
pub struct ModuloSharing {
    peers: FxHashMap<BelId, Vec<BelId>>,
}

impl ModuloSharing {
    /// Errors when `min_ii` exceeds `contexts` or the chipdb's context copies
    /// do not line up as the FABulous generator lays them out.
    pub fn new(
        ctx: &Context,
        contexts: u32,
        min_ii: NonZeroU32,
    ) -> Result<Self, ContextLayoutError> {
        let min_ii = min_ii.get();
        if min_ii > contexts {
            return Err(ContextLayoutError::MinIiTooLarge { min_ii, contexts });
        }
        let mut peers = FxHashMap::default();
        for slot in physical_bels(ctx, contexts)? {
            for &(context, bel) in &slot {
                let shared = slot
                    .iter()
                    .filter(|&&(peer, _)| shares_hardware(context, peer, min_ii, contexts))
                    .map(|&(_, peer)| peer)
                    .collect();
                peers.insert(bel, shared);
            }
        }
        Ok(Self { peers })
    }

    /// Whether no copy that shares hardware with `bel` holds a cell while `bel` does.
    pub fn is_valid(&self, ctx: &Context, bel: BelId) -> bool {
        let occupied = |bel: BelId| ctx.bel(bel).bound_cell().is_some();
        !occupied(bel)
            || self
                .peers
                .get(&bel)
                .is_none_or(|peers| !peers.iter().copied().any(occupied))
    }
}

fn shares_hardware(context: u32, peer: u32, min_ii: u32, contexts: u32) -> bool {
    peer != context && (1..contexts).any(|j| (context + j * min_ii) % contexts == peer)
}

/// The `(context, BEL)` copies of each physical BEL. Constant and clock drivers
/// sit at negative z outside every context.
fn physical_bels(
    ctx: &Context,
    contexts: u32,
) -> Result<Vec<Vec<(u32, BelId)>>, ContextLayoutError> {
    let chipdb = ctx.chipdb();
    let mut tiles: BTreeMap<i32, Vec<BelId>> = BTreeMap::new();
    for bel in chipdb.bels().filter(|&bel| chipdb.bel_loc(bel).z >= 0) {
        tiles.entry(bel.tile()).or_default().push(bel);
    }
    let mut slots = Vec::new();
    for (tile, bels) in tiles {
        let uneven = || ContextLayoutError::UnevenTile {
            tile: chipdb.tile_name(tile),
            bels: bels.len(),
            contexts,
        };
        if bels.len() % contexts as usize != 0 {
            return Err(uneven());
        }
        let per_context = (bels.len() / contexts as usize) as i32;
        let mut by_base: BTreeMap<i32, Vec<(u32, BelId)>> = BTreeMap::new();
        for &bel in &bels {
            let context = chipdb.fabulous_bel_extra(bel).context;
            let base = chipdb.bel_loc(bel).z - context * per_context;
            if !(0..per_context).contains(&base) || !(0..contexts as i32).contains(&context) {
                return Err(uneven());
            }
            by_base.entry(base).or_default().push((context as u32, bel));
        }
        for slot in by_base.into_values() {
            check_copies(ctx, &slot)?;
            slots.push(slot);
        }
    }
    Ok(slots)
}

fn check_copies(ctx: &Context, slot: &[(u32, BelId)]) -> Result<(), ContextLayoutError> {
    let chipdb = ctx.chipdb();
    let clash = slot.iter().enumerate().find_map(|(i, &(context, bel))| {
        slot[i + 1..]
            .iter()
            .find(|&&(peer_context, peer)| {
                peer_context == context || chipdb.bel_type(peer) != chipdb.bel_type(bel)
            })
            .map(|&(_, peer)| (bel, peer))
    });
    match clash {
        Some((bel, peer)) => Err(ContextLayoutError::MismatchedCopy {
            bel: chipdb.bel_name(bel).to_owned(),
            peer: chipdb.bel_name(peer).to_owned(),
        }),
        None => Ok(()),
    }
}
