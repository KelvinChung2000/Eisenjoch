use std::ops::Range;
use std::sync::atomic::{AtomicU32, Ordering};

use himbaechel_chipdb::chipdb::{
    ChipDb as ReaderChipDb, RawRecords, RelNodeRefPod, TileInstPod, TileTypePod,
};

use super::{cores, offset, on_every_core, parts_of, zeroed, ChipDb, NodeId, WireId};

/// Numbers the wires of every tile consecutively, tile by tile.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct WireNumbers {
    pub(super) starts: Box<[u32]>,
}

impl WireNumbers {
    fn new(counts: impl Iterator<Item = usize>) -> Self {
        let mut starts = vec![0u32];
        let mut total = 0u32;
        for count in counts {
            total = u32::try_from(count)
                .ok()
                .and_then(|count| total.checked_add(count))
                .expect("a chipdb has at most u32::MAX wires");
            starts.push(total);
        }
        Self {
            starts: starts.into_boxed_slice(),
        }
    }

    fn tiles(&self) -> usize {
        self.starts.len() - 1
    }

    #[inline]
    fn len(&self) -> usize {
        self.starts[self.starts.len() - 1] as usize
    }

    #[inline]
    pub(super) fn number(&self, wire: WireId) -> u32 {
        let tile = usize::try_from(wire.tile()).expect("a tile is non-negative");
        let (start, end) = (self.starts[tile], self.starts[tile + 1]);
        let index = u32::try_from(wire.index()).expect("a wire index is non-negative");
        assert!(index < end - start, "wire {index} of tile {tile} exists");
        start + index
    }
}

/// The canonical wires found in one run of tiles.
#[derive(Default)]
struct Roots {
    connected: Vec<WireId>,
    isolated: Vec<WireId>,
    has_members: bool,
}

const ROOT_BIT: u32 = 1 << 31;

/// The canonical wire of each node, and the node of each tile wire.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Nodes {
    pub(super) wire_numbers: WireNumbers,
    pub(super) of_wire: Box<[u32]>,
    pub(super) wires: Box<[WireId]>,
    /// How many nodes have arcs. Those nodes come first.
    pub(super) connected: usize,
}

impl Nodes {
    pub(super) fn new(chipdb: &ChipDb) -> Self {
        let tile_insts = chipdb.chip_info().tile_insts.get();
        let tile_types = chipdb.chip_info().tile_types.get();
        let wire_numbers = WireNumbers::new(
            tile_insts
                .iter()
                .map(|inst| tile_types[inst.tile_type as usize].wires.len()),
        );
        assert!(
            wire_numbers.len() < (ROOT_BIT as usize),
            "a chipdb has fewer than 2^31 wires"
        );

        let tile_parts: Vec<Range<usize>> = parts_of(wire_numbers.tiles()).collect();
        let mut of_wire: Box<[u32]> = zeroed(wire_numbers.len());

        let roots = collect_roots(
            chipdb,
            tile_insts,
            tile_types,
            &wire_numbers,
            &tile_parts,
            &mut of_wire,
        );
        let connected: usize = roots.iter().map(|part| part.connected.len()).sum();
        let isolated: usize = roots.iter().map(|part| part.isolated.len()).sum();
        let has_members = roots.iter().any(|part| part.has_members);
        let mut wires: Box<[WireId]> =
            vec![WireId::new(0, 0); connected + isolated].into_boxed_slice();

        place_roots(
            &wire_numbers,
            &tile_parts,
            roots,
            connected,
            has_members,
            &mut wires,
            &mut of_wire,
        );
        if has_members {
            remap_members_in_place(&mut of_wire);
        }

        Self {
            wire_numbers,
            of_wire,
            wires,
            connected,
        }
    }

    #[inline]
    pub(super) fn of(&self, wire: WireId) -> NodeId {
        NodeId::from_raw(self.of_wire[self.wire_numbers.number(wire) as usize])
    }
}

/// Walk each tile's routing shape once, writing member -> root wire numbers into
/// `of_wire` and partitioning roots into connected and isolated lists.
fn collect_roots(
    chipdb: &ChipDb,
    tile_insts: &[TileInstPod],
    tile_types: &[TileTypePod],
    wire_numbers: &WireNumbers,
    tile_parts: &[Range<usize>],
    of_wire: &mut [u32],
) -> Vec<Roots> {
    let mut rest = of_wire;
    let mut slices: Vec<(Range<usize>, u32, &mut [u32])> = Vec::with_capacity(tile_parts.len());
    for tiles in tile_parts {
        let start = wire_numbers.starts[tiles.start];
        let end = wire_numbers.starts[tiles.end];
        let (slice, tail) = rest.split_at_mut((end - start) as usize);
        rest = tail;
        slices.push((tiles.clone(), start, slice));
    }

    on_every_core(slices.into_iter(), |(tiles, part_wire_start, out)| {
        let mut roots = Roots::default();
        for tile in tiles {
            let tile_i32 = i32::try_from(tile).expect("a tile fits i32");
            let tile_wires = tile_types[tile_insts[tile].tile_type as usize].wires.get();
            let local_base = (wire_numbers.starts[tile] - part_wire_start) as usize;
            let mut visited = 0i32;

            chipdb.tile_node_refs_cb(tile_i32, |index, node_ref| {
                visited = index + 1;
                let wire = WireId::new(tile_i32, index);
                match node_ref.dx_mode {
                    RelNodeRefPod::MODE_TILE_WIRE => {
                        let info = &tile_wires[index as usize];
                        if !info.pips_downhill.is_empty() || !info.pips_uphill.is_empty() {
                            roots.connected.push(wire);
                        } else {
                            roots.isolated.push(wire);
                        }
                    }
                    RelNodeRefPod::MODE_IS_ROOT => {
                        let info = &tile_wires[index as usize];
                        let has_arcs = !info.pips_downhill.is_empty()
                            || !info.pips_uphill.is_empty()
                            || chipdb
                                .node_shape(ReaderChipDb::node_shape_idx(node_ref))
                                .tile_wires
                                .get()
                                .iter()
                                .any(|tw| {
                                    let t = chipdb.rel_tile(
                                        tile_i32,
                                        i32::from(tw.dx),
                                        i32::from(tw.dy),
                                    );
                                    let m_info = &tile_types
                                        [tile_insts[t as usize].tile_type as usize]
                                        .wires
                                        .get()[tw.wire as usize];
                                    !m_info.pips_downhill.is_empty()
                                        || !m_info.pips_uphill.is_empty()
                                });
                        if has_arcs {
                            roots.connected.push(wire);
                        } else {
                            roots.isolated.push(wire);
                        }
                    }
                    _ => {
                        let root = chipdb.member_root(wire, node_ref);
                        out[local_base + index as usize] =
                            wire_numbers.starts[root.tile() as usize] + root.index() as u32;
                        roots.has_members = true;
                    }
                }
            });

            for index in visited..tile_wires.len() as i32 {
                let wire = WireId::new(tile_i32, index);
                let info = &tile_wires[index as usize];
                if !info.pips_downhill.is_empty() || !info.pips_uphill.is_empty() {
                    roots.connected.push(wire);
                } else {
                    roots.isolated.push(wire);
                }
            }
        }
        roots
    })
}

/// Copy per-part roots into `wires` and mark root slots in `of_wire` with their
/// node id (plus `ROOT_BIT` when member slots remain to be resolved).
fn place_roots(
    wire_numbers: &WireNumbers,
    tile_parts: &[Range<usize>],
    roots: Vec<Roots>,
    connected: usize,
    has_members: bool,
    wires: &mut [WireId],
    of_wire: &mut [u32],
) {
    let root_mark = if has_members { ROOT_BIT } else { 0 };
    let (mut conn_rest, mut iso_rest) = wires.split_at_mut(connected);
    let mut of_wire_rest = of_wire;
    let mut conn_base = 0usize;
    let mut iso_base = connected;
    let mut jobs = Vec::with_capacity(tile_parts.len());

    for (tiles, part) in tile_parts.iter().zip(roots) {
        let wire_start = wire_numbers.starts[tiles.start];
        let wire_end = wire_numbers.starts[tiles.end];
        let (local_of_wire, tail) = of_wire_rest.split_at_mut((wire_end - wire_start) as usize);
        of_wire_rest = tail;

        let conn_len = part.connected.len();
        let iso_len = part.isolated.len();
        let (conn_out, conn_tail) = conn_rest.split_at_mut(conn_len);
        conn_rest = conn_tail;
        let (iso_out, iso_tail) = iso_rest.split_at_mut(iso_len);
        iso_rest = iso_tail;

        jobs.push((
            part,
            wire_start,
            local_of_wire,
            conn_base,
            conn_out,
            iso_base,
            iso_out,
        ));
        conn_base += conn_len;
        iso_base += iso_len;
    }

    on_every_core(
        jobs.into_iter(),
        |(part, wire_start, local_of_wire, conn_base, conn_out, iso_base, iso_out)| {
            conn_out.copy_from_slice(&part.connected);
            iso_out.copy_from_slice(&part.isolated);
            for (i, &w) in part.connected.iter().enumerate() {
                let w_num = wire_numbers.starts[w.tile() as usize] + w.index() as u32;
                local_of_wire[(w_num - wire_start) as usize] = offset(conn_base + i) | root_mark;
            }
            for (i, &w) in part.isolated.iter().enumerate() {
                let w_num = wire_numbers.starts[w.tile() as usize] + w.index() as u32;
                local_of_wire[(w_num - wire_start) as usize] = offset(iso_base + i) | root_mark;
            }
        },
    );
}

/// Resolve each member slot (`ROOT_BIT` clear) to its root slot's node id in place,
/// then clear `ROOT_BIT` from all root slots.
fn remap_members_in_place(of_wire: &mut [u32]) {
    let atomic_of_wire = AtomicU32::from_mut_slice(of_wire);
    on_every_core(parts_of(atomic_of_wire.len()), |range| {
        for idx in range {
            let val = atomic_of_wire[idx].load(Ordering::Relaxed);
            if val & ROOT_BIT == 0 {
                let root_val = atomic_of_wire[val as usize].load(Ordering::Relaxed);
                debug_assert!(root_val & ROOT_BIT != 0);
                atomic_of_wire[idx].store(root_val & !ROOT_BIT, Ordering::Relaxed);
            }
        }
    });
    let step = of_wire.len().div_ceil(cores() * 8).max(1);
    on_every_core(of_wire.chunks_mut(step), |chunk| {
        for slot in chunk {
            *slot &= !ROOT_BIT;
        }
    });
}
