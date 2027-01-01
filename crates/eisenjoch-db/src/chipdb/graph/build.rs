use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Mutex;

use himbaechel_chipdb::chipdb::{
    ChipDb as ReaderChipDb, RawRecords, RelNodeRefPod, TileInstPod, TileTypePod, TileWireDataPod,
};
use rustc_hash::{FxBuildHasher, FxHashMap, FxHashSet};

use super::bundles::Bundles;
use super::nodes::Nodes;
use super::{
    cores, offset, parts_of, run_groups, zeroed, ArcClass, Arcs, ArcsPart, ChipDb, Extent, NodeId,
    PipClass, TimingClass, WireId,
};

/// What fixes the pips and classes of the arcs that enter a node at one tile wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct EntryWire {
    tile_type: i32,
    wire: i32,
    node_timing: i32,
}

/// Dense index over `(tile_type, wire)` pairs for small per-wire-type lookup tables.
struct TypeWireOffsets {
    starts: Box<[u32]>,
    total: usize,
}

impl TypeWireOffsets {
    fn new(tile_types: &[TileTypePod]) -> Self {
        let mut starts = Vec::with_capacity(tile_types.len());
        let mut total = 0usize;
        for tile_type in tile_types {
            starts.push(offset(total));
            total += tile_type.wires.len();
        }
        Self {
            starts: starts.into_boxed_slice(),
            total,
        }
    }

    #[inline]
    fn base(&self, tile_type: i32) -> usize {
        self.starts[tile_type as usize] as usize
    }

    #[inline]
    fn index(&self, tile_type: i32, wire: i32) -> usize {
        self.base(tile_type) + wire as usize
    }
}

/// Sentinel timing indices outside the valid `>= -1` range.
const ENTRY_EMPTY: i32 = i32::MIN;
const ENTRY_MULTI: i32 = i32::MIN + 1;

/// Sentinel in `ClassNumbers::numbers` for an unused `(pip, node)` timing pair.
const ABSENT_CLASS: u16 = u16::MAX;

/// The number of every timing class in use, by pip index and then node index.
struct ClassNumbers {
    nodes: usize,
    numbers: Box<[u16]>,
}

impl ClassNumbers {
    /// Numbers `classes`, which are sorted, in their order.
    fn new(classes: &[TimingClass]) -> Self {
        let past = |index: fn(&TimingClass) -> i32| {
            let last = classes.iter().map(index).max();
            last.map_or(0, |last| Self::slot(last) + 1)
        };
        let (pips, nodes) = (past(|class| class.pip), past(|class| class.node));
        let mut numbers = vec![ABSENT_CLASS; pips * nodes].into_boxed_slice();
        for (index, class) in classes.iter().enumerate() {
            numbers[Self::slot(class.pip) * nodes + Self::slot(class.node)] = ArcClass::at(index).0;
        }
        Self { nodes, numbers }
    }

    /// Slot 0 is for no timing, index -1.
    #[inline]
    fn slot(timing: i32) -> usize {
        usize::try_from(timing + 1).expect("a timing index is at least -1")
    }

    #[inline]
    fn class_of(&self, pip_timing: i32, node_timing: i32) -> ArcClass {
        let raw = self.numbers[Self::slot(pip_timing) * self.nodes + Self::slot(node_timing)];
        debug_assert!(
            raw != ABSENT_CLASS,
            "every pip enters a node at a wire already numbered"
        );
        ArcClass(raw)
    }

    #[inline]
    fn pip_class(&self, pip: i32, class: TimingClass) -> PipClass {
        PipClass {
            pip: u16::try_from(pip).expect("a pip index fits u16"),
            class: self.class_of(class.pip, class.node),
        }
    }
}

/// Visit every tile wire of a canonical root `wire` in `node_members_cb` order,
/// passing `(member_wire, tile_type_idx, &TileWireDataPod)`.
#[inline]
fn visit_root_members(
    chipdb: &ChipDb,
    tile_insts: &[TileInstPod],
    tile_types: &[TileTypePod],
    wire: WireId,
    mut visit: impl FnMut(WireId, i32, &TileWireDataPod),
) {
    let root_tile = wire.tile();
    let root_tt = tile_insts[root_tile as usize].tile_type;
    let root_info = &tile_types[root_tt as usize].wires.get()[wire.index() as usize];
    visit(wire, root_tt, root_info);
    let Some(node_ref) = chipdb.node_ref(wire) else {
        return;
    };
    if node_ref.dx_mode != RelNodeRefPod::MODE_IS_ROOT {
        return;
    }
    let shape = chipdb.node_shape(ReaderChipDb::node_shape_idx(node_ref));
    for member in shape.tile_wires.get() {
        let tile = chipdb.rel_tile(root_tile, i32::from(member.dx), i32::from(member.dy));
        let member_wire = WireId::new(tile, i32::from(member.wire));
        if member_wire != wire {
            let tt = tile_insts[tile as usize].tile_type;
            let info = &tile_types[tt as usize].wires.get()[member_wire.index() as usize];
            visit(member_wire, tt, info);
        }
    }
}

/// What the arcs of the connected nodes need: how much room, and which classes.
struct Survey {
    downhill: Vec<(usize, Extent)>,
    uphill: Vec<(usize, Extent)>,
    node_timings: Box<[i32]>,
    /// A wire at which each kind of entry happens.
    entries: BTreeMap<EntryWire, WireId>,
}

impl Survey {
    fn new(chipdb: &ChipDb, nodes: &Nodes, tt_offsets: &TypeWireOffsets) -> Self {
        let tile_insts = chipdb.chip_info().tile_insts.get();
        let tile_types = chipdb.chip_info().tile_types.get();
        let mut node_timings: Box<[i32]> = zeroed(nodes.connected);
        let parts: Vec<Range<usize>> = parts_of(nodes.connected).collect();
        let num_parts = parts.len();

        let mut rest = &mut *node_timings;
        let mut items: Vec<(usize, Range<usize>, &mut [i32])> = Vec::with_capacity(num_parts);
        for (index, part) in parts.into_iter().enumerate() {
            let (slice, tail) = rest.split_at_mut(part.len());
            rest = tail;
            items.push((index, part, slice));
        }

        let queue = Mutex::new(items.into_iter());
        let worker = || {
            let mut entries: FxHashMap<EntryWire, WireId> = FxHashMap::default();
            let mut seen_single = vec![ENTRY_EMPTY; tt_offsets.total];
            let mut extents = Vec::new();
            loop {
                let next = queue
                    .lock()
                    .expect("no thread panics while taking a survey part")
                    .next();
                let Some((index, part, timings_out)) = next else {
                    break;
                };
                let (mut downhill, mut uphill) = (Extent::default(), Extent::default());
                let count = part.len();
                for (&wire, timing_slot) in nodes.wires[part].iter().zip(timings_out.iter_mut()) {
                    let root_tile = wire.tile();
                    let root_tt = tile_insts[root_tile as usize].tile_type;
                    let root_info =
                        &tile_types[root_tt as usize].wires.get()[wire.index() as usize];
                    let node_shape = chipdb
                        .node_ref(wire)
                        .filter(|nr| nr.dx_mode == RelNodeRefPod::MODE_IS_ROOT)
                        .map(|nr| chipdb.node_shape(ReaderChipDb::node_shape_idx(nr)));
                    let timing = node_shape.map_or(root_info.timing_idx, |shape| shape.timing_idx);
                    *timing_slot = timing;

                    let mut record_member = |member: WireId, tt: i32, info: &TileWireDataPod| {
                        downhill.add(info.pips_downhill.len());
                        let up_len = info.pips_uphill.len();
                        uphill.add(up_len);
                        if up_len > 0 {
                            let seen = &mut seen_single[tt_offsets.index(tt, member.index())];
                            if *seen == timing {
                                return;
                            }
                            if *seen == ENTRY_EMPTY {
                                *seen = timing;
                            }
                            let entry = EntryWire {
                                tile_type: tt,
                                wire: member.index(),
                                node_timing: timing,
                            };
                            entries.entry(entry).or_insert(member);
                        }
                    };

                    record_member(wire, root_tt, root_info);
                    if let Some(shape) = node_shape {
                        for member in shape.tile_wires.get() {
                            let tile = chipdb.rel_tile(
                                root_tile,
                                i32::from(member.dx),
                                i32::from(member.dy),
                            );
                            let member_wire = WireId::new(tile, i32::from(member.wire));
                            if member_wire != wire {
                                let tt = tile_insts[tile as usize].tile_type;
                                let info = &tile_types[tt as usize].wires.get()
                                    [member_wire.index() as usize];
                                record_member(member_wire, tt, info);
                            }
                        }
                    }
                }
                extents.push((index, (count, downhill), (count, uphill)));
            }
            (extents, entries)
        };

        let worker_results = std::thread::scope(|scope| {
            let workers: Vec<_> = (1..cores()).map(|_| scope.spawn(worker)).collect();
            let mut results = Vec::with_capacity(workers.len() + 1);
            results.push(worker());
            for handle in workers {
                results.push(handle.join().expect("a survey worker finishes"));
            }
            results
        });

        let mut downhill = vec![(0usize, Extent::default()); num_parts];
        let mut uphill = vec![(0usize, Extent::default()); num_parts];
        let mut entries = BTreeMap::new();
        for (extents, local_entries) in worker_results {
            for (index, down, up) in extents {
                downhill[index] = down;
                uphill[index] = up;
            }
            for (entry, wire) in local_entries {
                entries.entry(entry).or_insert(wire);
            }
        }

        Self {
            downhill,
            uphill,
            node_timings,
            entries,
        }
    }
}

/// The timing classes in use, and the pips that enter a node at each [`EntryWire`].
struct Classes {
    timing_classes: Vec<TimingClass>,
    numbers: ClassNumbers,
    entry_pips: FxHashMap<EntryWire, u32>,
    /// Fast path for `(tile_type, wire)` entries that appear with only one `node_timing`.
    entry_fast: Box<[(i32, u32)]>,
    bundles: Bundles,
}

impl Classes {
    fn new(
        chipdb: &ChipDb,
        entries: &BTreeMap<EntryWire, WireId>,
        tt_offsets: &TypeWireOffsets,
    ) -> Self {
        let tile_types = chipdb.chip_info().tile_types.get();
        let entering = |(entry, member): (&EntryWire, &WireId)| {
            let tile_type = &tile_types[entry.tile_type as usize];
            let tile_pips = tile_type.pips.get();
            let node = entry.node_timing;
            let pips = tile_type.wires.get()[member.index() as usize]
                .pips_uphill
                .get()
                .iter();
            pips.map(move |&index| {
                let pip = tile_pips[index as usize].timing_idx;
                (index, TimingClass { pip, node })
            })
        };
        let classes = entries.iter().flat_map(entering).map(|(_, class)| class);
        let mut timing_classes: Vec<TimingClass> = classes
            .collect::<FxHashSet<TimingClass>>()
            .into_iter()
            .collect();
        timing_classes.sort_unstable();
        let numbers = ClassNumbers::new(&timing_classes);
        let mut bundles = Bundles::default();
        let mut entry_pips: FxHashMap<EntryWire, _> =
            FxHashMap::with_capacity_and_hasher(entries.len(), FxBuildHasher);
        let mut entry_fast = vec![(ENTRY_EMPTY, 0u32); tt_offsets.total].into_boxed_slice();
        let mut pip_buf = Vec::new();
        for (entry, member) in entries {
            pip_buf.clear();
            pip_buf.extend(
                entering((entry, member)).map(|(index, class)| numbers.pip_class(index, class)),
            );
            let start = bundles.start_of(&pip_buf);
            entry_pips.insert(*entry, start);
            let slot = &mut entry_fast[tt_offsets.index(entry.tile_type, entry.wire)];
            if slot.0 == ENTRY_EMPTY {
                *slot = (entry.node_timing, start);
            } else if slot.0 != entry.node_timing {
                slot.0 = ENTRY_MULTI;
            }
        }
        Self {
            timing_classes,
            numbers,
            entry_pips,
            entry_fast,
            bundles,
        }
    }
}

/// Writes the arcs of runs of nodes into their places.
struct ArcsWriter<'a> {
    chipdb: &'a ChipDb,
    nodes: &'a Nodes,
    node_timings: &'a [i32],
    classes: &'a Classes,
    tt_offsets: &'a TypeWireOffsets,
}

impl ArcsWriter<'_> {
    /// Write the arcs of the nodes in `range`. The pips of the downhill arcs store dense
    /// bundle ids in the [`Bundles`] this returns.
    fn write(
        &self,
        range: Range<usize>,
        downhill: &mut ArcsPart<'_>,
        uphill: &mut ArcsPart<'_>,
    ) -> Bundles {
        let chipdb = self.chipdb;
        let width = chipdb.width();
        let tile_insts = chipdb.chip_info().tile_insts.get();
        let tile_types = chipdb.chip_info().tile_types.get();
        let wire_starts = &*self.nodes.wire_numbers.starts;
        let of_wire = &*self.nodes.of_wire;

        let mut leaving = Bundles::default();
        let mut last_bundle = vec![u32::MAX; self.tt_offsets.total];
        let (mut far, mut bundle) = (Vec::new(), Vec::new());
        let timed_wires = self.nodes.wires[range.clone()]
            .iter()
            .zip(&self.node_timings[range]);

        let mut cached_tile = -1i32;
        let mut cached_xy = (0i16, 0i16);

        for (&wire, &timing) in timed_wires {
            downhill.open_node();
            uphill.open_node();
            visit_root_members(chipdb, tile_insts, tile_types, wire, |member, tt, info| {
                let up = info.pips_uphill.get();
                let down = info.pips_downhill.get();
                if up.is_empty() && down.is_empty() {
                    return;
                }
                let tile = member.tile();
                let xy = if tile == cached_tile {
                    cached_xy
                } else {
                    let x = tile % width;
                    let y = tile / width;
                    let xy = (
                        i16::try_from(x).expect("a tile x fits i16"),
                        i16::try_from(y).expect("a tile y fits i16"),
                    );
                    cached_tile = tile;
                    cached_xy = xy;
                    xy
                };
                let tile_pips = tile_types[tt as usize].pips.get();
                let wire_base = wire_starts[tile as usize];
                let tw_idx = self.tt_offsets.index(tt, member.index());

                if !up.is_empty() {
                    far.clear();
                    far.extend(up.iter().map(|&pip_idx| {
                        let src_wire = tile_pips[pip_idx as usize].src_wire as u32;
                        NodeId::from_raw(of_wire[(wire_base + src_wire) as usize])
                    }));
                    let (fast_timing, fast_pip) = self.classes.entry_fast[tw_idx];
                    let first_pip = if fast_timing == timing {
                        fast_pip
                    } else {
                        self.classes.entry_pips[&EntryWire {
                            tile_type: tt,
                            wire: member.index(),
                            node_timing: timing,
                        }]
                    };
                    uphill.write(xy, &far, first_pip);
                }

                if !down.is_empty() {
                    far.clear();
                    bundle.clear();
                    for &pip_idx in down {
                        let pip_data = &tile_pips[pip_idx as usize];
                        let dst_wire = pip_data.dst_wire as u32;
                        let node = NodeId::from_raw(of_wire[(wire_base + dst_wire) as usize]);
                        let node_timing = self.node_timings[node.index()];
                        let class = self
                            .classes
                            .numbers
                            .class_of(pip_data.timing_idx, node_timing);
                        far.push(node);
                        bundle.push(PipClass {
                            pip: u16::try_from(pip_idx).expect("a pip index fits u16"),
                            class,
                        });
                    }
                    let last = &mut last_bundle[tw_idx];
                    if *last == u32::MAX || !leaving.matches(*last, &bundle) {
                        *last = leaving.id_of(&bundle);
                    }
                    downhill.write(xy, &far, *last);
                }
            });
        }
        leaving
    }
}

struct ArcGroups {
    ranges: Vec<Range<usize>>,
    downhill: Vec<(usize, Extent)>,
    uphill: Vec<(usize, Extent)>,
}

/// Partition the fine-grained survey parts into at most `max_groups` contiguous,
/// arc-balanced groups so each worker thread builds one deterministic [`Bundles`].
fn group_by_arcs(
    downhill: &[(usize, Extent)],
    uphill: &[(usize, Extent)],
    max_groups: usize,
) -> ArcGroups {
    if downhill.is_empty() {
        return ArcGroups {
            ranges: Vec::new(),
            downhill: Vec::new(),
            uphill: Vec::new(),
        };
    }
    let groups_cap = max_groups.max(1).min(downhill.len());
    let total_arcs: usize = downhill
        .iter()
        .zip(uphill)
        .map(|((_, d), (_, u))| d.arcs + u.arcs)
        .sum();
    let target = total_arcs.div_ceil(groups_cap).max(1);

    let mut ranges = Vec::with_capacity(groups_cap);
    let mut down_groups = Vec::with_capacity(groups_cap);
    let mut up_groups = Vec::with_capacity(groups_cap);

    let mut node_start = 0usize;
    let mut group_nodes = 0usize;
    let mut group_down = Extent::default();
    let mut group_up = Extent::default();
    let mut group_arcs = 0usize;

    for (i, (&(count, d_ext), &(_, u_ext))) in downhill.iter().zip(uphill).enumerate() {
        let remaining_parts = downhill.len() - i;
        let remaining_groups = groups_cap - ranges.len();
        if group_nodes > 0
            && remaining_groups > 1
            && (group_arcs >= target || remaining_parts < remaining_groups)
        {
            ranges.push(node_start..node_start + group_nodes);
            down_groups.push((group_nodes, group_down));
            up_groups.push((group_nodes, group_up));
            node_start += group_nodes;
            group_nodes = 0;
            group_down = Extent::default();
            group_up = Extent::default();
            group_arcs = 0;
        }
        group_nodes += count;
        group_down.merge(d_ext);
        group_up.merge(u_ext);
        group_arcs += d_ext.arcs + u_ext.arcs;
    }
    if group_nodes > 0 {
        ranges.push(node_start..node_start + group_nodes);
        down_groups.push((group_nodes, group_down));
        up_groups.push((group_nodes, group_up));
    }

    ArcGroups {
        ranges,
        downhill: down_groups,
        uphill: up_groups,
    }
}

pub(super) struct BuiltArcs {
    pub(super) timing_classes: Box<[TimingClass]>,
    pub(super) pips: Box<[PipClass]>,
    pub(super) downhill: Arcs,
    pub(super) uphill: Arcs,
}

pub(super) fn build_arcs(chipdb: &ChipDb, nodes: &Nodes) -> BuiltArcs {
    let tt_offsets = TypeWireOffsets::new(chipdb.chip_info().tile_types.get());
    let survey = Survey::new(chipdb, nodes, &tt_offsets);
    let mut classes = Classes::new(chipdb, &survey.entries, &tt_offsets);
    let ArcGroups {
        ranges,
        downhill: down_groups,
        uphill: up_groups,
    } = group_by_arcs(&survey.downhill, &survey.uphill, cores());
    let mut downhill = Arcs::with_room(nodes.wires.len(), &down_groups);
    let mut uphill = Arcs::with_room(nodes.wires.len(), &up_groups);
    assert_eq!(
        downhill.nodes.len(),
        uphill.nodes.len(),
        "every pip leaves one node and enters one node"
    );
    let writer = ArcsWriter {
        chipdb,
        nodes,
        node_timings: &survey.node_timings,
        classes: &classes,
        tt_offsets: &tt_offsets,
    };
    let jobs: Vec<_> = ranges
        .into_iter()
        .zip(downhill.split(&down_groups).zip(uphill.split(&up_groups)))
        .collect();
    let parts = run_groups(jobs, |(range, (mut downhill, mut uphill))| {
        let leaving = writer.write(range, &mut downhill, &mut uphill);
        (leaving, downhill.tiles)
    });
    drop(survey);
    let rewrite_jobs: Vec<_> = parts
        .into_iter()
        .map(|(leaving, tiles)| {
            let moves = classes.bundles.absorb(&leaving);
            (tiles, moves)
        })
        .collect();
    run_groups(rewrite_jobs, |(tiles, moves)| {
        for tile in tiles {
            tile.first_pip = moves[tile.first_pip as usize];
        }
    });
    BuiltArcs {
        timing_classes: classes.timing_classes.into_boxed_slice(),
        pips: classes.bundles.pips.into_boxed_slice(),
        downhill,
        uphill,
    }
}
