use super::chip::ConstIdStr;
use super::*;
use crate::common::{ClockEdge, DelayPair, DelayQuad, DelayT, TimingPortClass};
use crate::netlist::PortType;
use crate::read_packed;
use std::borrow::Cow;
use std::ffi::CStr;

/// Where a chipdb keeps the FASM names of its pips and BELs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FasmNaming {
    /// A `FasmFeaturePod` in each pip's and BEL's `extra_data`.
    ExtraData,
    /// FABulous's bitstream spec: pip `{src}.{dst}` and BEL prefix `{bel}`, both within the tile.
    FabulousNames,
    /// Himbächel xilinx: `extra_data` holds `XlnxPipExtraDataPOD` and `XlnxBelExtraDataPOD`,
    /// from which the uarch's `fasm.cc` derives features. Eisenjoch has no port, so none are readable.
    XilinxUnported,
}

impl FasmNaming {
    pub(super) fn of(uarch: &[u8]) -> Self {
        match uarch {
            b"FABulous" => FasmNaming::FabulousNames,
            b"xilinx" => FasmNaming::XilinxUnported,
            _ => FasmNaming::ExtraData,
        }
    }
}

impl ChipDb {
    fn tile_type_checked(&self, tile: i32) -> Option<&TileTypePod> {
        let ci = self.chip_info();
        let tile_idx = usize::try_from(tile).ok()?;
        let inst = ci.tile_insts.get().get(tile_idx)?;
        let tt_idx: i32 = unsafe { read_packed!(*inst, tile_type) };
        let tt_usize = usize::try_from(tt_idx).ok()?;
        ci.tile_types.get().get(tt_usize)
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

    /// Whether the chipdb has a wire at `wire`'s tile and index.
    pub fn has_wire(&self, wire: WireId) -> bool {
        self.wire_info_checked(wire).is_some()
    }

    /// Whether the chipdb has a pip at `pip`'s tile and index.
    pub fn has_pip(&self, pip: PipId) -> bool {
        self.pip_info_checked(pip).is_some()
    }

    #[inline]
    pub fn chip_info(&self) -> &ChipInfoPod {
        unsafe { &*self.chip_info }
    }

    #[inline]
    pub fn chip_magic(&self) -> i32 {
        unsafe { read_packed!(*self.chip_info(), magic) }
    }

    #[inline]
    pub fn chip_db_version(&self) -> i32 {
        unsafe { read_packed!(*self.chip_info(), version) }
    }

    /// Size of the constid table, including id 0 (the empty string).
    ///
    /// The table is the arch's `constids.inc` followed by the strings the
    /// database embeds itself, and its indices are the ids that appear
    /// throughout the database -- cell timing `type_variant`, pin names, and so
    /// on. The place-and-route `Context` seeds its `IdStringPool` from this so
    /// the two share one index space, as nextpnr's single global pool does.
    #[inline]
    pub fn num_constids(&self) -> usize {
        self.constid_strs.len()
    }

    /// Canonical constid for `index`, or `index` itself when unknown.
    ///
    /// Two constids that spell the same string share a canonical value, so
    /// `constid_canon(a) == constid_canon(b)` answers the same question as
    /// comparing the strings, without touching either.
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

    fn constid_table(&self) -> &crate::chipdb::chip::ConstIdCanon {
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
            crate::chipdb::chip::ConstIdCanon { canon, by_name }
        })
    }

    pub fn constid_str(&self, index: i32) -> Option<&str> {
        if index < 0 || (index as usize) >= self.constid_strs.len() {
            return None;
        }
        match &self.constid_strs[index as usize] {
            ConstIdStr::Embedded(ptr) => Some(unsafe {
                let cstr = CStr::from_ptr(*ptr as *const std::ffi::c_char);
                cstr.to_str().unwrap_or("<invalid utf8>")
            }),
            ConstIdStr::Known(s) => Some(s.as_str()),
            ConstIdStr::Missing => None,
        }
    }

    pub fn extra_constids(&self) -> &[RelPtr<u8>] {
        let ci = self.chip_info();
        if ci.extra_constids.is_null() {
            return &[];
        }
        let data = unsafe { &*ci.extra_constids.get() };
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
        unsafe { read_packed!(*inst, tile_type) }
    }

    #[inline]
    pub fn bel_info(&self, bel: BelId) -> &BelDataPod {
        self.bel_info_checked(bel)
            .expect("bel_info: BEL index out of bounds")
    }

    /// Whether the chipdb declares `bel` a global buffer: himbaechel's
    /// `BEL_FLAG_GLOBAL`, which the arch's database generator sets. Nets a
    /// global buffer drives run on dedicated global routing.
    #[inline]
    pub fn bel_is_global(&self, bel: BelId) -> bool {
        let flags: u32 = unsafe { read_packed!(*self.bel_info(bel), flags) };
        flags & BelDataPod::FLAG_GLOBAL != 0
    }

    /// The dedicated global routing network: every node that only global
    /// buffers can drive, directly or through other such nodes. Empty when
    /// the chipdb flags no BEL as global.
    ///
    /// "Only" is what keeps this to dedicated resources: a node that general
    /// fabric can also drive — a local mux a clock can enter, a BEL input —
    /// is ordinary routing even when a global reaches it. The network is
    /// identified from the chipdb's own flags and connectivity, so no arch's
    /// wire names are involved. Built once, on first use.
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
        if dx == RelNodeRefPod::MODE_ROW_CONST as i32 {
            y * w
        } else if dx == RelNodeRefPod::MODE_GLB_CONST as i32 {
            0
        } else {
            (x + dx) + (y + dy) * w
        }
    }

    #[inline]
    pub fn width(&self) -> i32 {
        unsafe { read_packed!(*self.chip_info(), width) }
    }

    #[inline]
    pub fn height(&self) -> i32 {
        unsafe { read_packed!(*self.chip_info(), height) }
    }

    #[inline]
    pub fn num_tiles(&self) -> i32 {
        self.width() * self.height()
    }

    /// The 32-bit packing of this chipdb's tile wires. Built once, on first use.
    pub fn dense_wires(&self) -> DenseWires {
        *self.dense_wires.get_or_init(|| {
            let max_tile_wires = self
                .chip_info()
                .tile_types
                .get()
                .iter()
                .map(|tile_type| tile_type.wires.get().len())
                .max()
                .unwrap_or(0);
            DenseWires::new(self.num_tiles(), max_tile_wires)
        })
    }

    /// The consecutive numbering of this chipdb's tile wires. Built once, on first use.
    pub fn flat_wires(&self) -> &FlatWires {
        self.flat_wires.get_or_init(|| {
            FlatWires::new(
                self.iter_tile_elements(|tt| tt.wires.get().len())
                    .map(|(_, count)| count),
            )
        })
    }

    /// The consecutive numbering of this chipdb's pips. Built once, on first use.
    pub fn flat_pips(&self) -> &FlatPips {
        self.flat_pips.get_or_init(|| {
            FlatPips::new(
                self.iter_tile_elements(|tt| tt.pips.get().len())
                    .map(|(_, count)| count),
            )
        })
    }

    pub fn name(&self) -> &str {
        let ptr = self.chip_info().name.get();
        unsafe {
            let cstr = CStr::from_ptr(ptr as *const std::ffi::c_char);
            cstr.to_str().unwrap_or("<invalid utf8>")
        }
    }

    pub fn uarch(&self) -> &str {
        let ptr = self.chip_info().uarch.get();
        unsafe {
            let cstr = CStr::from_ptr(ptr as *const std::ffi::c_char);
            cstr.to_str().unwrap_or("<invalid utf8>")
        }
    }

    #[inline]
    pub fn tile_shape_index(&self, tile: i32) -> i32 {
        let inst = self.tile_inst(tile);
        unsafe { read_packed!(*inst, shape) }
    }

    #[inline]
    pub fn tile_shape_timing_index(&self, tile: i32) -> i32 {
        let shape = self.tile_shape(tile);
        unsafe { read_packed!(*shape, timing_index) }
    }

    #[inline]
    pub fn tile_shape(&self, tile: i32) -> &TileRoutingShapePod {
        let shape_idx = self.tile_shape_index(tile);
        &self.chip_info().tile_shapes.get()[shape_idx as usize]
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
            let tt_idx: i32 = unsafe { read_packed!(*inst, tile_type) };
            let tt = &tile_types[tt_idx as usize];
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
        let info = self.bel_info(bel);
        self.constid_str(info.name()).unwrap_or("<unknown>")
    }

    pub fn bel_type(&self, bel: BelId) -> &str {
        let info = self.bel_info(bel);
        self.constid_str(info.bel_type()).unwrap_or("<unknown>")
    }

    pub fn bel_loc(&self, bel: BelId) -> Loc {
        let (x, y) = self.tile_xy(bel.tile());
        let info = self.bel_info(bel);
        Loc::new(x, y, info.z() as i32)
    }

    pub fn pip_timing_index(&self, pip: PipId) -> i32 {
        let info = self.pip_info(pip);
        unsafe { read_packed!(*info, timing_idx) }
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
        let info = self.pip_info(pip);
        let src_wire: i32 = unsafe { read_packed!(*info, src_wire) };
        WireId::new(pip.tile(), src_wire)
    }

    /// The pip's destination as the tile wire in the pip's own tile: where a
    /// search enters the driven node, which can be far from the node's root.
    #[inline]
    pub fn pip_dst_tile_wire(&self, pip: PipId) -> WireId {
        let info = self.pip_info(pip);
        let dst_wire: i32 = unsafe { read_packed!(*info, dst_wire) };
        WireId::new(pip.tile(), dst_wire)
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
        let info = self.wire_info(wire);
        unsafe { read_packed!(*info, flags) }
    }

    pub fn wire_name(&self, wire: WireId) -> &str {
        let info = self.wire_info(wire);
        let name_id: i32 = unsafe { read_packed!(*info, name) };
        self.constid_str(name_id).unwrap_or("<unknown>")
    }

    pub fn wire_type(&self, wire: WireId) -> &str {
        let info = self.wire_info(wire);
        let wire_type_id: i32 = unsafe { read_packed!(*info, wire_type) };
        self.constid_str(wire_type_id).unwrap_or("<unknown>")
    }

    pub fn tile_name(&self, tile: i32) -> String {
        let inst = self.tile_inst(tile);
        let prefix = unsafe { read_packed!(*inst, name_prefix) };
        let prefix = self
            .constid_str(prefix)
            .expect("chipdb tile name prefix names a valid constid");
        let (x, y) = self.tile_xy(tile);
        format!("{prefix}X{x}Y{y}")
    }

    pub fn tile_type_name(&self, tile: i32) -> &str {
        let tt = self.tile_type(tile);
        let type_name_id: i32 = unsafe { read_packed!(*tt, type_name) };
        self.constid_str(type_name_id).unwrap_or("<unknown>")
    }

    fn fasm_naming(&self) -> FasmNaming {
        FasmNaming::of(self.uarch().as_bytes())
    }

    /// The pip's FASM feature relative to its tile, or `None` when the chipdb carries none.
    pub fn pip_fasm_feature(&self, pip: PipId) -> Option<Cow<'_, str>> {
        match self.fasm_naming() {
            FasmNaming::FabulousNames => Some(Cow::Owned(format!(
                "{}.{}",
                self.wire_name(self.pip_src_tile_wire(pip)),
                self.wire_name(self.pip_dst_tile_wire(pip)),
            ))),
            FasmNaming::ExtraData => Self::fasm_feature_id(&self.pip_info(pip).extra_data)
                .map(|feature| Cow::Borrowed(self.fasm_feature_name(feature))),
            FasmNaming::XilinxUnported => None,
        }
    }

    /// The prefix of the BEL's parameter features relative to its tile, or `None` when the chipdb carries none.
    pub fn bel_fasm_prefix(&self, bel: BelId) -> Option<&str> {
        match self.fasm_naming() {
            FasmNaming::FabulousNames => Some(self.bel_name(bel)),
            FasmNaming::ExtraData => Self::fasm_feature_id(&self.bel_info(bel).extra_data)
                .map(|feature| self.fasm_feature_name(feature)),
            FasmNaming::XilinxUnported => None,
        }
    }

    fn fasm_feature_id(extra_data: &RelPtr<u8>) -> Option<i32> {
        if extra_data.is_null() {
            return None;
        }
        let pod = unsafe { &*(extra_data.get() as *const FasmFeaturePod) };
        Some(unsafe { read_packed!(*pod, feature) })
    }

    fn fasm_feature_name(&self, feature: i32) -> &str {
        self.constid_str(feature)
            .expect("chipdb FASM feature names a valid constid")
    }

    /// Get the chip extra data (packing rules, etc.), if present.
    pub fn chip_extra_data(&self) -> Option<&ChipExtraDataPod> {
        let ci = self.chip_info();
        if ci.extra_data.is_null() {
            return None;
        }
        Some(unsafe { &*(ci.extra_data.get() as *const ChipExtraDataPod) })
    }

    // =====================================================================
    // Packer query methods
    // =====================================================================

    /// Find all wires in a tile type that connect to multiple BEL pins.
    /// Returns: Vec<(wire_index, Vec<(bel_index, pin_constid)>)>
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

    /// Find tile type indices that contain BELs of the given type.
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

    /// Count BELs of a given type in a tile type.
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

    /// Get a tile type by its tile type index (not tile instance index).
    pub fn tile_type_by_index(&self, tt_idx: i32) -> &TileTypePod {
        &self.chip_info().tile_types.get()[tt_idx as usize]
    }

    /// Get the number of tile types.
    pub fn num_tile_types(&self) -> usize {
        self.chip_info().tile_types.get().len()
    }

    // =====================================================================
    // Speed grade and timing lookups
    // =====================================================================

    /// Get a speed grade by index. Returns None if index is out of range.
    pub fn speed_grade(&self, index: usize) -> Option<&SpeedGradePod> {
        self.chip_info().speed_grades.get().get(index)
    }

    /// Number of speed grades available.
    pub fn num_speed_grades(&self) -> usize {
        self.chip_info().speed_grades.get().len()
    }

    /// Get PIP timing data from a speed grade. Returns None if no timing data.
    pub fn pip_timing<'a>(
        &'a self,
        speed_grade: &'a SpeedGradePod,
        pip: PipId,
    ) -> Option<&'a PipTimingPod> {
        let idx = self.pip_timing_index(pip);
        if idx < 0 {
            return None;
        }
        speed_grade.pip_classes.get().get(idx as usize)
    }

    /// Get node timing data for a wire from a speed grade.
    ///
    /// Checks if the wire is part of a global routing node (via tile shape)
    /// or uses its local timing index.
    pub fn node_timing<'a>(
        &'a self,
        speed_grade: &'a SpeedGradePod,
        wire: WireId,
    ) -> Option<&'a NodeTimingPod> {
        let idx = self.wire_timing_index(wire);
        if idx < 0 {
            return None;
        }
        let classes = speed_grade.node_classes.get();
        classes.get(idx as usize)
    }

    /// If wire `wire_idx` in `tile` is a routing node root, return its NodeShapePod.
    pub fn wire_node_shape(&self, tile: i32, wire_idx: usize) -> Option<&NodeShapePod> {
        let shape = self.tile_shape(tile);
        let node_ref = shape.wire_to_node.get().get(wire_idx)?;
        let dx_mode: i16 = unsafe { read_packed!(*node_ref, dx_mode) };
        if dx_mode != RelNodeRefPod::MODE_IS_ROOT {
            return None;
        }
        let shape_idx = Self::node_shape_idx(node_ref);
        self.chip_info().node_shapes.get().get(shape_idx as usize)
    }

    /// Compute the node shape index from a root node ref.
    ///
    /// Matches C++: `uint16_t(dy) | (uint32_t(wire) << 16)`
    pub(super) fn node_shape_idx(node_ref: &RelNodeRefPod) -> u32 {
        let dy: i16 = unsafe { read_packed!(*node_ref, dy) };
        let wire: u16 = unsafe { read_packed!(*node_ref, wire) };
        (dy as u16 as u32) | ((wire as u32) << 16)
    }

    /// Get the timing index for a wire, checking node shapes first.
    fn wire_timing_index(&self, wire: WireId) -> i32 {
        let tile = wire.tile();
        let wire_idx = wire.index();
        let shape = self.tile_shape(tile);
        let wire_to_node = shape.wire_to_node.get();
        if let Some(node_ref) = wire_to_node.get(wire_idx as usize) {
            let dx_mode: i16 = unsafe { read_packed!(*node_ref, dx_mode) };
            if dx_mode == RelNodeRefPod::MODE_IS_ROOT {
                let shape_idx = Self::node_shape_idx(node_ref);
                let node_shapes = self.chip_info().node_shapes.get();
                if let Some(ns) = node_shapes.get(shape_idx as usize) {
                    let timing_idx: i32 = unsafe { read_packed!(*ns, timing_idx) };
                    return timing_idx;
                }
            } else if dx_mode != RelNodeRefPod::MODE_TILE_WIRE {
                let dy: i16 = unsafe { read_packed!(*node_ref, dy) };
                let wire_field: u16 = unsafe { read_packed!(*node_ref, wire) };
                let root_tile = self.rel_tile(tile, dx_mode as i32, dy as i32);
                return self.wire_timing_index(WireId::new(root_tile, wire_field as i32));
            }
        }
        // Tile-local wire: use wire's own timing_idx.
        let wire_data = self.wire_info(wire);
        unsafe { read_packed!(*wire_data, timing_idx) }
    }

    /// The one identity of the routing node `wire` belongs to: the node's root
    /// tile wire, or `wire` itself when it is tile-local or already the root.
    ///
    /// A node is one electrical conductor that the chipdb spreads over every
    /// tile it crosses, so it has as many tile wires as tiles. Routing state
    /// keyed by tile wire therefore grows with node length; keyed by this, it
    /// grows with the number of nodes. Every `WireId` the chipdb hands out
    /// (pip endpoints, BEL pin wires, [`ChipDb::wires`]) is already canonical;
    /// this is for ids built from raw tile-wire indices.
    ///
    /// Matches upstream himbaechel's `normalise_wire`.
    #[inline]
    pub fn canonical_wire(&self, wire: WireId) -> WireId {
        let tile = wire.tile();
        let Some(node_ref) = self
            .tile_shape(tile)
            .wire_to_node
            .get()
            .get(wire.index() as usize)
        else {
            return wire;
        };
        let dx_mode: i16 = unsafe { read_packed!(*node_ref, dx_mode) };
        if dx_mode == RelNodeRefPod::MODE_TILE_WIRE || dx_mode == RelNodeRefPod::MODE_IS_ROOT {
            return wire;
        }
        let dy: i16 = unsafe { read_packed!(*node_ref, dy) };
        let root_wire: u16 = unsafe { read_packed!(*node_ref, wire) };
        WireId::new(
            self.rel_tile(tile, dx_mode as i32, dy as i32),
            root_wire as i32,
        )
    }

    /// Return a stable identifier for the multi-tile routing node `wire`
    /// belongs to, or `None` if it is tile-local. Callers that iterate
    /// `node_wires_cb` on many members of the same node can use this to
    /// guard against redundant O(N) walks.
    #[inline]
    pub fn node_id(&self, wire: WireId) -> Option<u64> {
        let tile = wire.tile();
        let wire_idx = wire.index();
        let shape = self.tile_shape(tile);
        let wire_to_node = shape.wire_to_node.get();
        let node_ref = wire_to_node.get(wire_idx as usize)?;
        let dx_mode: i16 = unsafe { read_packed!(*node_ref, dx_mode) };
        if dx_mode == RelNodeRefPod::MODE_TILE_WIRE {
            return None;
        }
        let (root_tile, shape_idx) = if dx_mode == RelNodeRefPod::MODE_IS_ROOT {
            (tile, Self::node_shape_idx(node_ref))
        } else {
            let dy: i16 = unsafe { read_packed!(*node_ref, dy) };
            let w: u16 = unsafe { read_packed!(*node_ref, wire) };
            let root_tile = self.rel_tile(tile, dx_mode as i32, dy as i32);
            let root_shape = self.tile_shape(root_tile);
            let root_w2n = root_shape.wire_to_node.get();
            let root_ref = root_w2n.get(w as usize)?;
            (root_tile, Self::node_shape_idx(root_ref))
        };
        Some(((root_tile as u64) << 32) | (shape_idx as u64))
    }

    /// Call `f` for each wire in the same routing node as `wire` (excluding `wire` itself).
    ///
    /// Does nothing if the wire is tile-local (not part of a multi-tile node).
    /// Avoids allocation, unlike `node_wires()`.
    #[inline]
    pub fn node_wires_cb<F: FnMut(WireId)>(&self, wire: WireId, mut f: F) {
        let tile = wire.tile();
        let wire_idx = wire.index();
        let shape = self.tile_shape(tile);
        let wire_to_node = shape.wire_to_node.get();

        let Some(node_ref) = wire_to_node.get(wire_idx as usize) else {
            return;
        };
        let dx_mode: i16 = unsafe { read_packed!(*node_ref, dx_mode) };

        if dx_mode == RelNodeRefPod::MODE_TILE_WIRE {
            return;
        }

        let (root_tile, shape_idx) = if dx_mode == RelNodeRefPod::MODE_IS_ROOT {
            (tile, Self::node_shape_idx(node_ref))
        } else {
            let dy: i16 = unsafe { read_packed!(*node_ref, dy) };
            let w: u16 = unsafe { read_packed!(*node_ref, wire) };
            let root_tile = self.rel_tile(tile, dx_mode as i32, dy as i32);
            let root_shape = self.tile_shape(root_tile);
            let root_w2n = root_shape.wire_to_node.get();
            if let Some(root_ref) = root_w2n.get(w as usize) {
                (root_tile, Self::node_shape_idx(root_ref))
            } else {
                return;
            }
        };

        let node_shapes = self.chip_info().node_shapes.get();
        let Some(ns) = node_shapes.get(shape_idx as usize) else {
            return;
        };

        let tile_wires = ns.tile_wires.get();
        for tw in tile_wires {
            let dx: i16 = unsafe { read_packed!(*tw, dx) };
            let dy: i16 = unsafe { read_packed!(*tw, dy) };
            let w: i16 = unsafe { read_packed!(*tw, wire) };
            let dest_tile = self.rel_tile(root_tile, dx as i32, dy as i32);
            let nw = WireId::new(dest_tile, w as i32);
            if nw != wire {
                f(nw);
            }
        }
    }

    /// Get all wires that belong to the same routing node as the given wire.
    ///
    /// Returns an empty Vec if the wire is tile-local (not part of a node).
    /// Otherwise returns all wires in the node, including the input wire itself.
    pub fn node_wires(&self, wire: WireId) -> Vec<WireId> {
        let mut result = Vec::new();
        self.node_wires_cb(wire, |nw| result.push(nw));
        if !result.is_empty() {
            result.push(wire);
        }
        result
    }

    /// Binary search a sorted RelSlice by a key extracted from each element.
    fn db_binary_search<T, F: Fn(&T) -> i32>(slice: &[T], key_fn: F, key: i32) -> Option<usize> {
        if slice.len() < 7 {
            // Linear scan for small slices (matches C++ pattern).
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

    /// Find cell timing index for a given type_variant constid index.
    pub fn cell_timing_index(
        &self,
        speed_grade: &SpeedGradePod,
        type_variant: i32,
    ) -> Option<usize> {
        let cell_types = speed_grade.cell_types.get();
        Self::db_binary_search(
            cell_types,
            |ct| unsafe { read_packed!(*ct, type_variant) },
            type_variant,
        )
    }

    /// Look up combinational delay through a cell pin.
    pub fn cell_delay(
        &self,
        speed_grade: &SpeedGradePod,
        type_idx: usize,
        from_port: i32,
        to_port: i32,
    ) -> Option<DelayQuad> {
        let delay = self.cell_comb_timing(speed_grade, type_idx, from_port, to_port)?;
        Some(DelayQuad::new(
            DelayPair::new(delay.fast_min, delay.fast_max),
            DelayPair::new(delay.slow_min, delay.slow_max),
        ))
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
        let to_pin_idx =
            Self::db_binary_search(pins, |pd| unsafe { read_packed!(*pd, pin) }, to_port)?;
        let tp = &pins[to_pin_idx];
        let comb_arcs = tp.comb_arcs.get();
        let arc_idx = Self::db_binary_search(
            comb_arcs,
            |arc| unsafe { read_packed!(*arc, input) },
            from_port,
        )?;
        let arc = &comb_arcs[arc_idx];
        Some(unsafe { read_packed!(*arc, delay) })
    }

    /// Look up register timing arcs (setup/hold/clk_to_q) for a cell pin.
    pub fn cell_reg_arcs<'a>(
        &self,
        speed_grade: &'a SpeedGradePod,
        type_idx: usize,
        port: i32,
    ) -> Option<&'a [CellPinRegArcPod]> {
        let ct = &speed_grade.cell_types.get()[type_idx];
        let pins = ct.pins.get();
        let pin_idx = Self::db_binary_search(pins, |pd| unsafe { read_packed!(*pd, pin) }, port)?;
        Some(pins[pin_idx].reg_arcs.get())
    }

    /// Look up the timing port class from the chipdb.
    pub fn port_timing_class(
        &self,
        speed_grade: &SpeedGradePod,
        type_idx: usize,
        port: i32,
        dir: PortType,
    ) -> TimingPortClass {
        let ct = &speed_grade.cell_types.get()[type_idx];
        let pins = ct.pins.get();
        let pin_idx = Self::db_binary_search(pins, |pd| unsafe { read_packed!(*pd, pin) }, port);
        let Some(pin_idx) = pin_idx else {
            return match dir {
                PortType::Out => TimingPortClass::Ignore,
                _ => TimingPortClass::Combinational,
            };
        };
        let pin = &pins[pin_idx];
        let flags: i32 = unsafe { read_packed!(*pin, flags) };
        let reg_arcs = pin.reg_arcs.get();

        match dir {
            PortType::In => {
                if flags & CellPinTimingPod::FLAG_CLK != 0 {
                    TimingPortClass::ClockInput
                } else if !reg_arcs.is_empty() {
                    TimingPortClass::RegisterInput
                } else {
                    TimingPortClass::Combinational
                }
            }
            _ => {
                if !reg_arcs.is_empty() {
                    TimingPortClass::RegisterOutput
                } else {
                    TimingPortClass::Combinational
                }
            }
        }
    }

    /// The four-corner clock-to-output delay of a register arc, as stored in the chipdb.
    pub fn reg_arc_clock_to_q(arc: &CellPinRegArcPod) -> TimingValue {
        unsafe { read_packed!(*arc, clk_q) }
    }

    /// Extract clocking info from a register timing arc.
    pub fn reg_arc_info(arc: &CellPinRegArcPod) -> RegArcInfo {
        let clock: i32 = unsafe { read_packed!(*arc, clock) };
        let edge: i32 = unsafe { read_packed!(*arc, edge) };
        let setup = unsafe { read_packed!(*arc, setup) };
        let hold = unsafe { read_packed!(*arc, hold) };
        let clk_q = unsafe { read_packed!(*arc, clk_q) };
        RegArcInfo {
            clock_port: clock,
            edge: if edge == 0 {
                ClockEdge::Rising
            } else {
                ClockEdge::Falling
            },
            setup: DelayPair::new(setup.fast_min, setup.slow_max),
            hold: DelayPair::new(hold.fast_min, hold.slow_max),
            clock_to_q: DelayQuad::new(
                DelayPair::new(clk_q.fast_min, clk_q.fast_max),
                DelayPair::new(clk_q.slow_min, clk_q.slow_max),
            ),
        }
    }

    /// Compute PIP delay using the RC model from C++ himbaechel.
    ///
    /// Formula: int_delay + in_cap * in_res / 1e6 + (out_res + node_res/2) * node_cap / 1e6
    #[inline]
    pub fn compute_pip_delay(&self, speed_grade: &SpeedGradePod, pip: PipId) -> DelayT {
        let pip_tmg = match self.pip_timing(speed_grade, pip) {
            Some(t) => t,
            None => return 100, // Default notional delay (matches C++)
        };

        let int_delay = unsafe { read_packed!(*pip_tmg, int_delay) };
        let mut total_delay = int_delay.slow_max as i64;

        // Source wire node resistance
        let src_wire = self.pip_src_wire(pip);
        if let Some(src_tmg) = self.node_timing(speed_grade, src_wire) {
            let src_res = unsafe { read_packed!(*src_tmg, res) };
            total_delay += (src_res.slow_max as i64) / 2;
        }

        // Destination wire node timing
        let dst_wire = self.pip_dst_wire(pip);
        if let Some(dst_tmg) = self.node_timing(speed_grade, dst_wire) {
            let out_res = unsafe { read_packed!(*pip_tmg, out_res) };
            let dst_res = unsafe { read_packed!(*dst_tmg, res) };
            let dst_cap = unsafe { read_packed!(*dst_tmg, cap) };
            total_delay += ((out_res.slow_max as i64 + dst_res.slow_max as i64 / 2)
                * dst_cap.slow_max as i64)
                / 1_000_000;
        }

        total_delay as DelayT
    }

    /// Compute wire delay from node timing data.
    pub fn compute_wire_delay(&self, speed_grade: &SpeedGradePod, wire: WireId) -> DelayQuad {
        if let Some(tmg) = self.node_timing(speed_grade, wire) {
            let delay = unsafe { read_packed!(*tmg, delay) };
            DelayQuad::new(
                DelayPair::new(delay.fast_min, delay.fast_max),
                DelayPair::new(delay.slow_min, delay.slow_max),
            )
        } else {
            DelayQuad::default()
        }
    }
}

/// Extracted register timing arc info.
pub struct RegArcInfo {
    pub clock_port: i32,
    pub edge: ClockEdge,
    pub setup: DelayPair,
    pub hold: DelayPair,
    pub clock_to_q: DelayQuad,
}
