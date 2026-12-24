use super::chip::ConstIdStr;
use super::{
    chip, BelDataPod, BelId, BelPinPod, BelPinRefPod, CellPinRegArcPod, CellPinTimingPod, ChipDb,
    ChipInfoPod, ChipInfoTailPod, Loc, NodeShapePod, NodeTimingPod, PipDataPod, PipId,
    PipTimingPod, RelNodeRefPod, RelPtr, SpeedGradePod, TileInstPod, TileRoutingShapePod,
    TileTypePod, TileWireDataPod, TimingValue, WireId,
};
use crate::common::{ClockEdge, DelayPair, DelayQuad, DelayT, TimingPortClass};
use crate::netlist::PortType;
use std::ffi::CStr;

const BINARY_SEARCH_MIN_LEN: usize = 7;
/// The delay in ps upstream Himbächel's `getPipDelay` gives a pip without
/// timing, whether its class or the speed grade itself is missing.
pub const NOTIONAL_PIP_DELAY: DelayT = 100;

/// # Safety
///
/// `start` must point to a string with a NUL at its end that lives for `'a`.
unsafe fn text<'a>(start: *const u8) -> &'a str {
    unsafe {
        CStr::from_ptr(start.cast())
            .to_str()
            .unwrap_or("<invalid utf8>")
    }
}

impl From<TimingValue> for DelayQuad {
    fn from(value: TimingValue) -> Self {
        Self::new(
            DelayPair::new(value.fast_min, value.fast_max),
            DelayPair::new(value.slow_min, value.slow_max),
        )
    }
}

impl ChipDb {
    fn tile_type_checked(&self, tile: i32) -> Option<&TileTypePod> {
        let ci = self.chip_info();
        let tile_idx = usize::try_from(tile).ok()?;
        let inst = ci.tile_insts.get().get(tile_idx)?;
        let tt = usize::try_from(inst.tile_type).ok()?;
        ci.tile_types.get().get(tt)
    }

    fn tile_inst_checked(&self, tile: i32) -> Option<&TileInstPod> {
        let tile_idx = usize::try_from(tile).ok()?;
        self.chip_info().tile_insts.get().get(tile_idx)
    }

    fn bel_info_checked(&self, bel: BelId) -> Option<&BelDataPod> {
        let tt = self.tile_type_checked(bel.tile())?;
        let bel_idx = usize::try_from(bel.index()).ok()?;
        tt.bels.get().get(bel_idx)
    }

    fn wire_info_checked(&self, wire: WireId) -> Option<&TileWireDataPod> {
        let tt = self.tile_type_checked(wire.tile())?;
        let wire_idx = usize::try_from(wire.index()).ok()?;
        tt.wires.get().get(wire_idx)
    }

    fn pip_info_checked(&self, pip: PipId) -> Option<&PipDataPod> {
        let tt = self.tile_type_checked(pip.tile())?;
        let pip_idx = usize::try_from(pip.index()).ok()?;
        tt.pips.get().get(pip_idx)
    }

    pub fn has_wire(&self, wire: WireId) -> bool {
        self.wire_info_checked(wire).is_some()
    }

    pub fn has_pip(&self, pip: PipId) -> bool {
        self.pip_info_checked(pip).is_some()
    }

    #[inline]
    pub fn chip_info(&self) -> &ChipInfoPod {
        unsafe { &*self.chip_info }
    }

    /// The fields of the root structure whose position depends on the format version.
    pub fn chip_info_tail(&self) -> &ChipInfoTailPod {
        unsafe { &*chip::tail(self.chip_info, self.version) }
    }

    #[inline]
    pub fn chip_magic(&self) -> i32 {
        self.chip_info().magic
    }

    #[inline]
    pub fn chip_db_version(&self) -> i32 {
        self.chip_info().version
    }

    /// Size of the constid table, id 0 (the empty string) included. Its indices are the ids used
    /// throughout the database.
    #[inline]
    pub fn num_constids(&self) -> usize {
        self.constid_strs.len()
    }

    /// Canonical constid for `index`, or `index` when unknown. Equal canonical values mean
    /// equal strings.
    #[inline]
    pub fn constid_canon(&self, index: i32) -> i32 {
        let table = self.constid_table();
        table.canon.get(index as usize).copied().unwrap_or(index)
    }

    /// Canonical constid for a name, or `None` if the chipdb has no such
    /// string and therefore no pin can match it.
    #[inline]
    pub fn constid_for_name(&self, name: &str) -> Option<i32> {
        self.constid_table().by_name.get(name).copied()
    }

    fn constid_table(&self) -> &chip::ConstIdCanon {
        self.constid_canon.get_or_init(|| {
            let mut by_name: rustc_hash::FxHashMap<String, i32> = rustc_hash::FxHashMap::default();
            let mut canon = vec![0i32; self.constid_strs.len()];
            for (i, slot) in canon.iter_mut().enumerate() {
                let idx = i as i32;
                match self.constid_str(idx) {
                    Some(s) => {
                        let rep = *by_name.entry(s.to_owned()).or_insert(idx);
                        *slot = rep;
                    }
                    None => *slot = idx,
                }
            }
            chip::ConstIdCanon { canon, by_name }
        })
    }

    pub fn constid_str(&self, index: i32) -> Option<&str> {
        match self.constid_strs.get(usize::try_from(index).ok()?)? {
            ConstIdStr::Embedded(ptr) => Some(unsafe { text(*ptr) }),
            ConstIdStr::Known(s) => Some(s.as_str()),
            ConstIdStr::Missing => None,
        }
    }

    pub fn extra_constids(&self) -> &[RelPtr<u8>] {
        let tail = self.chip_info_tail();
        if tail.extra_constids.is_null() {
            return &[];
        }
        let data = unsafe { &*tail.extra_constids.get() };
        data.bba_ids.get()
    }

    #[inline]
    pub fn tile_type(&self, tile: i32) -> &TileTypePod {
        self.tile_type_checked(tile)
            .expect("tile_type: tile index out of bounds")
    }

    #[inline]
    pub fn tile_type_index(&self, tile: i32) -> i32 {
        let inst = self
            .tile_inst_checked(tile)
            .expect("tile_type_index: tile index out of bounds");
        inst.tile_type
    }

    #[inline]
    pub fn bel_info(&self, bel: BelId) -> &BelDataPod {
        self.bel_info_checked(bel)
            .expect("bel_info: BEL index out of bounds")
    }

    /// himbaechel's `BEL_FLAG_GLOBAL`: nets this BEL drives run on dedicated global routing.
    #[inline]
    pub fn bel_is_global(&self, bel: BelId) -> bool {
        self.bel_info(bel).flags & BelDataPod::FLAG_GLOBAL != 0
    }

    /// Every node only global buffers can drive, directly or through other such nodes; empty
    /// when no BEL is flagged global. A node general fabric can also drive is ordinary routing.
    /// Built once, on first use.
    pub fn global_network(&self) -> &rustc_hash::FxHashSet<WireId> {
        self.global_network.get_or_init(|| {
            let mut net: rustc_hash::FxHashSet<WireId> = Default::default();
            let mut queue: Vec<WireId> = Vec::new();
            for bel in self.bels().filter(|&b| self.bel_is_global(b)) {
                for pin in self.bel_info(bel).pins.get() {
                    let (_, wire_idx, dir) = self.bel_pin_fields(pin);
                    if dir != PortType::Out as i32 {
                        continue;
                    }
                    let wire = self.canonical_wire(WireId::new(bel.tile(), wire_idx));
                    if net.insert(wire) {
                        queue.push(wire);
                    }
                }
            }
            while let Some(node) = queue.pop() {
                let mut next: Vec<WireId> = Vec::new();
                self.pips_downhill_cb(node, |pip| next.push(self.pip_dst_wire(pip)));
                for dst in next {
                    if net.contains(&dst) {
                        continue;
                    }
                    let mut only_global = true;
                    self.pips_uphill_cb(dst, |pip| {
                        only_global &= net.contains(&self.pip_src_wire(pip));
                    });
                    if only_global && net.insert(dst) {
                        queue.push(dst);
                    }
                }
            }
            net
        })
    }

    /// Extract (name_constid, wire_index, dir) from a BEL pin.
    #[inline]
    pub fn bel_pin_fields(&self, pin: &BelPinPod) -> (i32, i32, i32) {
        (pin.name(), pin.wire(), pin.dir())
    }

    #[inline]
    pub fn bel_pin_ref_bel(&self, pin_ref: &BelPinRefPod) -> i32 {
        pin_ref.bel()
    }

    #[inline]
    pub fn wire_info(&self, wire: WireId) -> &TileWireDataPod {
        self.wire_info_checked(wire)
            .expect("wire_info: wire index out of bounds")
    }

    #[inline]
    pub fn pip_info(&self, pip: PipId) -> &PipDataPod {
        self.pip_info_checked(pip)
            .expect("pip_info: pip index out of bounds")
    }

    #[inline]
    pub fn tile_xy(&self, tile: i32) -> (i32, i32) {
        let w = self.width();
        (tile % w, tile / w)
    }

    #[inline]
    pub fn tile_by_xy(&self, x: i32, y: i32) -> i32 {
        y * self.width() + x
    }

    #[inline]
    pub fn rel_tile(&self, base: i32, dx: i32, dy: i32) -> i32 {
        let w = self.width();
        let x = base % w;
        let y = base / w;
        if dx == i32::from(RelNodeRefPod::MODE_ROW_CONST) {
            y * w
        } else if dx == i32::from(RelNodeRefPod::MODE_GLB_CONST) {
            0
        } else {
            (x + dx) + (y + dy) * w
        }
    }

    #[inline]
    pub fn width(&self) -> i32 {
        self.chip_info().width
    }

    #[inline]
    pub fn height(&self) -> i32 {
        self.chip_info().height
    }

    #[inline]
    pub fn num_tiles(&self) -> i32 {
        self.width() * self.height()
    }

    pub fn name(&self) -> &str {
        unsafe { text(self.chip_info().name.get()) }
    }

    pub fn uarch(&self) -> &str {
        unsafe { text(self.chip_info().uarch.get()) }
    }

    #[inline]
    pub fn tile_shape_index(&self, tile: i32) -> i32 {
        self.tile_inst(tile).shape
    }

    #[inline]
    pub fn tile_shape_timing_index(&self, tile: i32) -> i32 {
        self.tile_shape(tile).timing_index
    }

    #[inline]
    pub fn tile_shape(&self, tile: i32) -> &TileRoutingShapePod {
        let shape_idx = self.tile_shape_index(tile);
        &self.chip_info().tile_shapes.get()[shape_idx as usize]
    }

    /// The entry of `wire` in its tile's routing shape. `None` for a wire past the end of the
    /// shape, which belongs to no node.
    #[inline]
    pub fn node_ref(&self, wire: WireId) -> Option<&RelNodeRefPod> {
        let shape = self.tile_shape(wire.tile());
        let index = wire.index() as usize;
        shape.wire_to_node.node_ref(self.version, index)
    }

    #[inline]
    pub fn node_shape(&self, index: u32) -> &NodeShapePod {
        &self.chip_info().node_shapes.get()[index as usize]
    }

    fn iter_tile_elements(
        &self,
        count_fn: fn(&TileTypePod) -> usize,
    ) -> impl Iterator<Item = (i32, usize)> + '_ {
        let ci = self.chip_info();
        let tile_insts = ci.tile_insts.get();
        let tile_types = ci.tile_types.get();

        tile_insts.iter().enumerate().map(move |(tile_idx, inst)| {
            let tt = &tile_types[inst.tile_type as usize];
            (tile_idx as i32, count_fn(tt))
        })
    }

    pub fn bels(&self) -> impl Iterator<Item = BelId> + '_ {
        self.iter_tile_elements(|tt| tt.bels.get().len())
            .flat_map(|(tile, count)| (0..count).map(move |i| BelId::new(tile, i as i32)))
    }

    /// Every routing node once, as its [canonical](Self::canonical_wire) wire.
    pub fn wires(&self) -> impl Iterator<Item = WireId> + '_ {
        self.tile_wires()
            .filter(move |&wire| self.canonical_wire(wire) == wire)
    }

    /// Every tile wire, node members included. Only for code that walks the
    /// chipdb's own per-tile structure; routing state is keyed by
    /// [`ChipDb::wires`].
    pub fn tile_wires(&self) -> impl Iterator<Item = WireId> + '_ {
        self.iter_tile_elements(|tt| tt.wires.get().len())
            .flat_map(|(tile, count)| (0..count).map(move |i| WireId::new(tile, i as i32)))
    }

    pub fn pips(&self) -> impl Iterator<Item = PipId> + '_ {
        self.iter_tile_elements(|tt| tt.pips.get().len())
            .flat_map(|(tile, count)| (0..count).map(move |i| PipId::new(tile, i as i32)))
    }

    pub fn bel_name(&self, bel: BelId) -> &str {
        self.constid_str(self.bel_info(bel).name())
            .unwrap_or("<unknown>")
    }

    pub fn bel_type(&self, bel: BelId) -> &str {
        self.constid_str(self.bel_info(bel).bel_type())
            .unwrap_or("<unknown>")
    }

    pub fn bel_loc(&self, bel: BelId) -> Loc {
        let (x, y) = self.tile_xy(bel.tile());
        let info = self.bel_info(bel);
        Loc::new(x, y, i32::from(info.z()))
    }

    pub fn pip_flags(&self, pip: PipId) -> u32 {
        self.pip_info(pip).flags
    }

    pub fn pip_timing_index(&self, pip: PipId) -> i32 {
        self.pip_info(pip).timing_idx
    }

    /// The node a pip is driven from, as its [canonical](Self::canonical_wire)
    /// wire.
    #[inline]
    pub fn pip_src_wire(&self, pip: PipId) -> WireId {
        self.canonical_wire(self.pip_src_tile_wire(pip))
    }

    /// The node a pip drives, as its [canonical](Self::canonical_wire) wire.
    #[inline]
    pub fn pip_dst_wire(&self, pip: PipId) -> WireId {
        self.canonical_wire(self.pip_dst_tile_wire(pip))
    }

    /// The pip's source as the tile wire in the pip's own tile: where the
    /// pip physically sits, not which node it reads.
    #[inline]
    pub fn pip_src_tile_wire(&self, pip: PipId) -> WireId {
        WireId::new(pip.tile(), self.pip_info(pip).src_wire)
    }

    /// The pip's destination as the tile wire in the pip's own tile: where a
    /// search enters the driven node, which can be far from the node's root.
    #[inline]
    pub fn pip_dst_tile_wire(&self, pip: PipId) -> WireId {
        WireId::new(pip.tile(), self.pip_info(pip).dst_wire)
    }

    /// Call `f` for every tile wire of `wire`'s node, `wire` included.
    #[inline]
    pub fn node_members_cb<F: FnMut(WireId)>(&self, wire: WireId, mut f: F) {
        f(wire);
        self.node_wires_cb(wire, f);
    }

    /// Call `f` for every pip driven by `wire`'s node, from whichever of its
    /// tiles the pip sits in.
    #[inline]
    pub fn pips_downhill_cb<F: FnMut(PipId)>(&self, wire: WireId, mut f: F) {
        self.node_members_cb(wire, |member| {
            for &pip_idx in self.wire_info(member).pips_downhill.get() {
                f(PipId::new(member.tile(), pip_idx));
            }
        });
    }

    /// Call `f` for every pip driving `wire`'s node, from whichever of its
    /// tiles the pip sits in.
    #[inline]
    pub fn pips_uphill_cb<F: FnMut(PipId)>(&self, wire: WireId, mut f: F) {
        self.node_members_cb(wire, |member| {
            for &pip_idx in self.wire_info(member).pips_uphill.get() {
                f(PipId::new(member.tile(), pip_idx));
            }
        });
    }

    #[inline]
    pub fn tile_inst(&self, tile: i32) -> &TileInstPod {
        self.tile_inst_checked(tile)
            .expect("tile_inst: tile index out of bounds")
    }

    pub fn wire_flags(&self, wire: WireId) -> i32 {
        self.wire_info(wire).flags
    }

    pub fn wire_name(&self, wire: WireId) -> &str {
        self.constid_str(self.wire_info(wire).name)
            .unwrap_or("<unknown>")
    }

    pub fn wire_type(&self, wire: WireId) -> &str {
        self.constid_str(self.wire_info(wire).wire_type)
            .unwrap_or("<unknown>")
    }

    pub fn tile_name(&self, tile: i32) -> String {
        let prefix = self
            .constid_str(self.tile_inst(tile).name_prefix)
            .expect("chipdb tile name prefix names a valid constid");
        let (x, y) = self.tile_xy(tile);
        format!("{prefix}X{x}Y{y}")
    }

    pub fn tile_type_name(&self, tile: i32) -> &str {
        self.constid_str(self.tile_type(tile).type_name)
            .unwrap_or("<unknown>")
    }

    /// `(wire_index, [(bel_index, pin_constid)])` for each wire on more than one BEL pin.
    pub fn shared_wires_in_tile_type(&self, tile_type_idx: i32) -> Vec<(i32, Vec<(i32, i32)>)> {
        let tt = &self.chip_info().tile_types.get()[tile_type_idx as usize];
        tt.wires
            .get()
            .iter()
            .enumerate()
            .filter_map(|(wi, wire)| {
                let bel_pins = wire.bel_pins.get();
                if bel_pins.len() > 1 {
                    let pins: Vec<(i32, i32)> =
                        bel_pins.iter().map(|bp| (bp.bel(), bp.pin())).collect();
                    Some((wi as i32, pins))
                } else {
                    None
                }
            })
            .collect()
    }

    pub fn compatible_tile_types_for_bel_type(&self, bel_type: &str) -> Vec<i32> {
        self.chip_info()
            .tile_types
            .get()
            .iter()
            .enumerate()
            .filter(|(_, tt)| {
                tt.bels.get().iter().any(|bel| {
                    self.constid_str(bel.bel_type())
                        .is_some_and(|s| s == bel_type)
                })
            })
            .map(|(i, _)| i as i32)
            .collect()
    }

    pub fn bel_count_in_tile_type(&self, tile_type_idx: i32, bel_type: &str) -> usize {
        let tt = &self.chip_info().tile_types.get()[tile_type_idx as usize];
        tt.bels
            .get()
            .iter()
            .filter(|bel| {
                self.constid_str(bel.bel_type())
                    .is_some_and(|s| s == bel_type)
            })
            .count()
    }

    /// By tile type index, not tile instance index.
    pub fn tile_type_by_index(&self, tt_idx: i32) -> &TileTypePod {
        &self.chip_info().tile_types.get()[tt_idx as usize]
    }

    pub fn num_tile_types(&self) -> usize {
        self.chip_info().tile_types.get().len()
    }

    pub fn speed_grade(&self, index: usize) -> Option<&SpeedGradePod> {
        self.chip_info().speed_grades.get().get(index)
    }

    pub fn num_speed_grades(&self) -> usize {
        self.chip_info().speed_grades.get().len()
    }

    pub fn pip_timing<'a>(
        &'a self,
        speed_grade: &'a SpeedGradePod,
        pip: PipId,
    ) -> Option<&'a PipTimingPod> {
        speed_grade.pip_class(self.pip_timing_index(pip))
    }

    /// Through the wire's node shape when it belongs to one, else its own timing index.
    pub fn node_timing<'a>(
        &'a self,
        speed_grade: &'a SpeedGradePod,
        wire: WireId,
    ) -> Option<&'a NodeTimingPod> {
        speed_grade.node_class(self.wire_timing_index(wire))
    }

    /// If wire `wire_idx` in `tile` is a routing node root, return its NodeShapePod.
    pub fn wire_node_shape(&self, tile: i32, wire_idx: usize) -> Option<&NodeShapePod> {
        let node_ref = self
            .node_ref(WireId::new(tile, wire_idx as i32))
            .filter(|node_ref| node_ref.dx_mode == RelNodeRefPod::MODE_IS_ROOT)?;
        Some(self.node_shape(Self::node_shape_idx(node_ref)))
    }

    /// Matches C++ `uint16_t(dy) | (uint32_t(wire) << 16)`.
    pub(super) fn node_shape_idx(node_ref: &RelNodeRefPod) -> u32 {
        u32::from(node_ref.dy as u16) | (u32::from(node_ref.wire) << 16)
    }

    /// The root of the node of `wire`, whose own reference `node_ref` leads there.
    #[inline]
    fn member_root(&self, wire: WireId, node_ref: &RelNodeRefPod) -> WireId {
        let (dx, dy) = (i32::from(node_ref.dx_mode), i32::from(node_ref.dy));
        WireId::new(self.rel_tile(wire.tile(), dx, dy), i32::from(node_ref.wire))
    }

    /// The tile of the root of the node of `wire` and the index of its shape. `None` if tile-local.
    #[inline(always)]
    fn node_root(&self, wire: WireId) -> Option<(i32, u32)> {
        let node_ref = self.node_ref(wire)?;
        match node_ref.dx_mode {
            RelNodeRefPod::MODE_TILE_WIRE => None,
            RelNodeRefPod::MODE_IS_ROOT => Some((wire.tile(), Self::node_shape_idx(node_ref))),
            _ => {
                let root = self.member_root(wire, node_ref);
                Some((root.tile(), Self::node_shape_idx(self.node_ref(root)?)))
            }
        }
    }

    /// The node timing class of `wire`: its node shape's when it belongs to one, else its own.
    /// Negative means no class, as in [`pip_timing_index`](Self::pip_timing_index).
    pub fn wire_timing_index(&self, wire: WireId) -> i32 {
        match self.node_root(wire) {
            Some((_, shape)) => self.node_shape(shape).timing_idx,
            None => self.wire_info(wire).timing_idx,
        }
    }

    /// The node's root tile wire, or `wire` itself when tile-local or already the root, so
    /// routing state grows per node rather than per tile crossed. Every `WireId` the chipdb
    /// hands out is already canonical. Matches himbaechel's `normalise_wire`.
    #[inline]
    pub fn canonical_wire(&self, wire: WireId) -> WireId {
        let Some(node_ref) = self.node_ref(wire) else {
            return wire;
        };
        match node_ref.dx_mode {
            RelNodeRefPod::MODE_TILE_WIRE | RelNodeRefPod::MODE_IS_ROOT => wire,
            _ => self.member_root(wire, node_ref),
        }
    }

    /// Stable id of the multi-tile node `wire` belongs to, `None` if tile-local; lets callers
    /// skip repeated O(N) node walks.
    #[inline]
    pub fn node_id(&self, wire: WireId) -> Option<u64> {
        let (root_tile, shape) = self.node_root(wire)?;
        Some(((root_tile as u64) << 32) | u64::from(shape))
    }

    /// Calls `f` for every other wire of `wire`'s multi-tile node; nothing if tile-local.
    #[inline]
    pub fn node_wires_cb<F: FnMut(WireId)>(&self, wire: WireId, mut f: F) {
        let Some((root_tile, shape)) = self.node_root(wire) else {
            return;
        };
        for member in self.node_shape(shape).tile_wires.get() {
            let tile = self.rel_tile(root_tile, i32::from(member.dx), i32::from(member.dy));
            let member = WireId::new(tile, i32::from(member.wire));
            if member != wire {
                f(member);
            }
        }
    }

    /// `slice` must be sorted by `key_fn`.
    fn db_binary_search<T, F: Fn(&T) -> i32>(slice: &[T], key_fn: F, key: i32) -> Option<usize> {
        if slice.len() < BINARY_SEARCH_MIN_LEN {
            for (i, item) in slice.iter().enumerate() {
                if key_fn(item) == key {
                    return Some(i);
                }
            }
            None
        } else {
            slice.binary_search_by(|item| key_fn(item).cmp(&key)).ok()
        }
    }

    pub fn cell_timing_index(
        &self,
        speed_grade: &SpeedGradePod,
        type_variant: i32,
    ) -> Option<usize> {
        let cell_types = speed_grade.cell_types.get();
        Self::db_binary_search(cell_types, |ct| ct.type_variant, type_variant)
    }

    pub fn cell_delay(
        &self,
        speed_grade: &SpeedGradePod,
        type_idx: usize,
        from_port: i32,
        to_port: i32,
    ) -> Option<DelayQuad> {
        self.cell_comb_timing(speed_grade, type_idx, from_port, to_port)
            .map(DelayQuad::from)
    }

    /// The four-corner combinational delay of a cell arc, as stored in the chipdb.
    pub fn cell_comb_timing(
        &self,
        speed_grade: &SpeedGradePod,
        type_idx: usize,
        from_port: i32,
        to_port: i32,
    ) -> Option<TimingValue> {
        let ct = &speed_grade.cell_types.get()[type_idx];
        let pins = ct.pins.get();
        let to_pin_idx = Self::db_binary_search(pins, |pd| pd.pin, to_port)?;
        let tp = &pins[to_pin_idx];
        let comb_arcs = tp.comb_arcs.get();
        let arc_idx = Self::db_binary_search(comb_arcs, |arc| arc.input, from_port)?;
        let arc = &comb_arcs[arc_idx];
        Some(arc.delay)
    }

    pub fn cell_reg_arcs<'a>(
        &self,
        speed_grade: &'a SpeedGradePod,
        type_idx: usize,
        port: i32,
    ) -> Option<&'a [CellPinRegArcPod]> {
        let ct = &speed_grade.cell_types.get()[type_idx];
        let pins = ct.pins.get();
        let pin_idx = Self::db_binary_search(pins, |pd| pd.pin, port)?;
        Some(pins[pin_idx].reg_arcs.get())
    }

    pub fn port_timing_class(
        &self,
        speed_grade: &SpeedGradePod,
        type_idx: usize,
        port: i32,
        dir: PortType,
    ) -> TimingPortClass {
        let ct = &speed_grade.cell_types.get()[type_idx];
        let pins = ct.pins.get();
        let pin_idx = Self::db_binary_search(pins, |pd| pd.pin, port);
        let Some(pin_idx) = pin_idx else {
            return match dir {
                PortType::Out => TimingPortClass::Ignore,
                _ => TimingPortClass::Combinational,
            };
        };
        let pin = &pins[pin_idx];
        let reg_arcs = pin.reg_arcs.get();

        match dir {
            PortType::In => {
                if pin.flags & CellPinTimingPod::FLAG_CLK != 0 {
                    TimingPortClass::ClockInput
                } else if !reg_arcs.is_empty() {
                    TimingPortClass::RegisterInput
                } else {
                    TimingPortClass::Combinational
                }
            }
            _ => {
                if reg_arcs.is_empty() {
                    TimingPortClass::Combinational
                } else {
                    TimingPortClass::RegisterOutput
                }
            }
        }
    }

    /// The four-corner clock-to-output delay of a register arc, as stored in the chipdb.
    pub fn reg_arc_clock_to_q(arc: &CellPinRegArcPod) -> TimingValue {
        arc.clk_q
    }

    pub fn reg_arc_info(arc: &CellPinRegArcPod) -> RegArcInfo {
        RegArcInfo {
            clock_port: arc.clock,
            edge: if arc.edge == 0 {
                ClockEdge::Rising
            } else {
                ClockEdge::Falling
            },
            setup: DelayPair::new(arc.setup.fast_min, arc.setup.slow_max),
            hold: DelayPair::new(arc.hold.fast_min, arc.hold.slow_max),
            clock_to_q: arc.clk_q.into(),
        }
    }

    /// PIP delay in ps. See [`SpeedGradePod::class_delay`].
    #[inline]
    pub fn compute_pip_delay(&self, speed_grade: &SpeedGradePod, pip: PipId) -> DelayT {
        speed_grade.class_delay(self.timing_class(pip))
    }

    /// What the delay of `pip` depends on besides the speed grade.
    #[inline]
    pub fn timing_class(&self, pip: PipId) -> TimingClass {
        TimingClass {
            pip: self.pip_timing_index(pip),
            node: self.wire_timing_index(self.pip_dst_tile_wire(pip)),
        }
    }

    pub fn compute_wire_delay(&self, speed_grade: &SpeedGradePod, wire: WireId) -> DelayQuad {
        self.node_timing(speed_grade, wire)
            .map_or_default(|timing| timing.delay.into())
    }
}

pub struct RegArcInfo {
    pub clock_port: i32,
    pub edge: ClockEdge,
    pub setup: DelayPair,
    pub hold: DelayPair,
    pub clock_to_q: DelayQuad,
}

/// The indices of the timing classes that a PIP's delay depends on at each speed grade: its own
/// and that of the node it drives. An index is negative where there is no class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimingClass {
    pub pip: i32,
    pub node: i32,
}

impl SpeedGradePod {
    fn pip_class(&self, index: i32) -> Option<&PipTimingPod> {
        self.pip_classes.get().get(usize::try_from(index).ok()?)
    }

    fn node_class(&self, index: i32) -> Option<&NodeTimingPod> {
        self.node_classes.get().get(usize::try_from(index).ok()?)
    }

    /// PIP delay in ps as upstream Himbächel's `getPipDelay` gives it with `fast_pip_delays`.
    ///
    /// Formula: int_delay + (out_res + node_res/2) * node_cap / 1e6, resistance in mOhm and
    /// capacitance in fF. Fast mode has no input load capacitance, so the source node adds nothing.
    pub fn class_delay(&self, class: TimingClass) -> DelayT {
        let Some(pip) = self.pip_class(class.pip) else {
            return NOTIONAL_PIP_DELAY;
        };
        let mut total_delay = i64::from(pip.int_delay.slow_max);
        if let Some(node) = self.node_class(class.node) {
            total_delay += ((i64::from(pip.out_res.slow_max) + i64::from(node.res.slow_max) / 2)
                * i64::from(node.cap.slow_max))
                / 1_000_000;
        }
        total_delay as DelayT
    }
}
