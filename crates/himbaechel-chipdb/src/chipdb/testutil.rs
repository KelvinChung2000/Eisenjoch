//! Synthetic in-memory chipdb blobs for tests (`feature = "test-utils"`).

use std::marker::PhantomData;
use std::mem::{self, offset_of};

use super::pod::*;
use super::relptr::{RelPtr, RelSlice};
use super::{FormatVersion, CHIPDB_MAGIC};
use crate::netlist::PortType;

pub struct SyntheticChipDbBuilder {
    buf: Vec<u8>,
}

/// Wire RC of the pip W0 -> W1: the pip's output resistance (mOhm), the node class W1
/// belongs to (negative for none) and that class's resistance (mOhm) and capacitance (fF).
#[derive(Clone, Copy)]
pub struct SyntheticWireRc {
    pub pip_out_res: TimingValue,
    pub driven_node_class: i32,
    pub node_res: TimingValue,
    pub node_cap: TimingValue,
}

impl From<PipRc> for SyntheticWireRc {
    fn from(rc: PipRc) -> Self {
        Self {
            pip_out_res: SyntheticChipDbBuilder::tv(rc.out_res, rc.out_res),
            driven_node_class: 0,
            node_res: SyntheticChipDbBuilder::tv(rc.node_res, rc.node_res),
            node_cap: SyntheticChipDbBuilder::tv(rc.node_cap, rc.node_cap),
        }
    }
}

impl SyntheticWireRc {
    const ZERO_RC: TimingValue = TimingValue {
        fast_min: 0,
        fast_max: 0,
        slow_min: 0,
        slow_max: 0,
    };

    pub const NONE: Self = Self {
        pip_out_res: Self::ZERO_RC,
        driven_node_class: 0,
        node_res: Self::ZERO_RC,
        node_cap: Self::ZERO_RC,
    };
}

impl SyntheticChipDbBuilder {
    fn append_str(&mut self, s: &str) -> usize {
        let offset = self.buf.len();
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
        offset
    }

    fn append_val<T>(&mut self, val: &T) -> usize {
        let offset = self.buf.len();
        let bytes = unsafe {
            std::slice::from_raw_parts(val as *const T as *const u8, mem::size_of::<T>())
        };
        self.buf.extend_from_slice(bytes);
        offset
    }

    fn write_at<T>(&mut self, offset: usize, val: &T) {
        let bytes = unsafe {
            std::slice::from_raw_parts(val as *const T as *const u8, mem::size_of::<T>())
        };
        self.buf[offset..offset + bytes.len()].copy_from_slice(bytes);
    }

    fn rel_offset(field_pos: usize, target_pos: usize) -> i32 {
        (target_pos as isize - field_pos as isize) as i32
    }

    fn make_relptr<T>(field_pos: usize, target_pos: usize) -> RelPtr<T> {
        RelPtr {
            offset: Self::rel_offset(field_pos, target_pos),
            _phantom: PhantomData,
        }
    }

    fn make_relslice<T>(field_pos: usize, target_pos: usize, length: u32) -> RelSlice<T> {
        RelSlice {
            offset: Self::rel_offset(field_pos, target_pos),
            length,
            _phantom: PhantomData,
        }
    }

    fn null_relptr<T>() -> RelPtr<T> {
        RelPtr {
            offset: 0,
            _phantom: PhantomData,
        }
    }

    fn empty_relslice<T>() -> RelSlice<T> {
        RelSlice {
            offset: 0,
            length: 0,
            _phantom: PhantomData,
        }
    }

    fn align(&mut self, alignment: usize) {
        let rem = self.buf.len() % alignment;
        if rem != 0 {
            self.buf.resize(self.buf.len() + (alignment - rem), 0);
        }
    }

    /// Append package `PKG` with one pad per `(tile, bel)` pair. A name already
    /// in the constid table reuses its id, as the upstream generator does.
    fn append_package(
        &mut self,
        base_strs: &[usize],
        constid_data_offset: usize,
        pads: &[(&str, &str)],
    ) -> usize {
        let mut strs = base_strs.to_vec();
        let mut intern = |db: &mut Self, s: &str| -> i32 {
            let existing = strs.iter().position(|&offset| {
                db.buf[offset..].split(|&b| b == 0).next() == Some(s.as_bytes())
            });
            existing.map_or_else(
                || {
                    strs.push(db.append_str(s));
                    strs.len() as i32 - 1
                },
                |index| index as i32,
            )
        };
        let package_name = intern(self, "PKG");
        let pad_ids: Vec<(i32, i32, i32)> = pads
            .iter()
            .enumerate()
            .map(|(i, (tile, bel))| {
                (
                    intern(self, &format!("P{i}")),
                    intern(self, tile),
                    intern(self, bel),
                )
            })
            .collect();

        self.align(4);
        let table_offset = self.buf.len();
        for &str_off in &strs {
            let field_pos = self.buf.len();
            let relptr: RelPtr<u8> = Self::make_relptr(field_pos, str_off);
            self.append_val(&relptr);
        }
        let bba_ids_field = constid_data_offset + offset_of!(ConstIdDataPod, bba_ids);
        let bba_ids: RelSlice<RelPtr<u8>> =
            Self::make_relslice(bba_ids_field, table_offset, strs.len() as u32);
        self.write_at(bba_ids_field, &bba_ids);

        let pads_offset = self.buf.len();
        for &(package_pin, tile, bel) in &pad_ids {
            self.append_val(&PadInfoPod {
                package_pin,
                tile,
                bel,
                pad_function: package_name,
                pad_bank: 0,
                flags: 0,
                extra_data: Self::null_relptr(),
            });
        }
        let package_offset = self.buf.len();
        let pads_field = package_offset + offset_of!(PackageInfoPod, pads);
        self.append_val(&PackageInfoPod {
            name: package_name,
            pads: Self::make_relslice(pads_field, pads_offset, pad_ids.len() as u32),
            extra_data: Self::null_relptr(),
        });
        package_offset
    }

    fn tv(fast: i32, slow: i32) -> TimingValue {
        TimingValue {
            fast_min: fast,
            fast_max: fast,
            slow_min: slow,
            slow_max: slow,
        }
    }

    /// The blob behind [`make_test_chipdb_with_rc`]; every string is a `bba_ids` entry
    /// (`known_id_count = 0`).
    pub fn build_minimal(rc: PipRc) -> Vec<u8> {
        Self::build(&[], rc.into())
    }

    /// [`Self::build_minimal`] plus one package whose pads name `(tile, bel)`
    /// strings, appended after the minimal layout so its offsets do not move.
    pub fn build_with_pads(pads: &[(&str, &str)]) -> Vec<u8> {
        Self::build(pads, SyntheticWireRc::NONE)
    }

    /// [`Self::build_minimal`] with the pip W0 -> W1 and the wire W1 timed by `rc`.
    pub fn build_with_wire_rc(rc: SyntheticWireRc) -> Vec<u8> {
        Self::build(&[], rc)
    }

    fn build(pads: &[(&str, &str)], rc: SyntheticWireRc) -> Vec<u8> {
        let mut db = SyntheticChipDbBuilder { buf: Vec::new() };

        let root_relptr_offset = 0usize;
        db.buf.resize(mem::size_of::<RelPtr<ChipInfoPod>>(), 0);

        let chip_info_offset = db.buf.len();
        let chip_info_size = mem::size_of::<ChipInfoPod>();
        db.buf.resize(chip_info_offset + chip_info_size, 0);
        let chip_info_tail_offset = db.buf.len();
        db.buf
            .resize(chip_info_tail_offset + mem::size_of::<ChipInfoTailPod>(), 0);

        let str_offsets = [
            db.append_str("LOGIC"),
            db.append_str("LUT0"),
            db.append_str("LUT6"),
            db.append_str("I0"),
            db.append_str("W0"),
            db.append_str("LOCAL"),
            db.append_str("W1"),
            db.append_str("TILE_0_0"),
            db.append_str("TILE_1_0"),
            db.append_str("TILE_0_1"),
            db.append_str("TILE_1_1"),
            db.append_str("O"),
            db.append_str("DEFAULT"),
        ];

        const ID_LOGIC: i32 = 0;
        const ID_LUT0: i32 = 1;
        const ID_LUT6: i32 = 2;
        const ID_I0: i32 = 3;
        const ID_W0: i32 = 4;
        const ID_LOCAL: i32 = 5;
        const ID_W1: i32 = 6;
        const ID_TILE_0_0: i32 = 7;
        const ID_TILE_1_0: i32 = 8;
        const ID_TILE_0_1: i32 = 9;
        const ID_TILE_1_1: i32 = 10;
        const ID_O: i32 = 11;
        const ID_DEFAULT: i32 = 12;

        // Chip name, uarch and generator are inline strings, not constids.
        let chip_name_offset = db.append_str("test_chip");
        let uarch_offset = db.append_str("test_uarch");
        let generator_offset = db.append_str("test_gen");

        db.align(4);
        let bba_ids_offset = db.buf.len();
        for &str_off in &str_offsets {
            let field_pos = db.buf.len();
            let relptr: RelPtr<u8> = Self::make_relptr(field_pos, str_off);
            db.append_val(&relptr);
        }

        let constid_data_offset = db.buf.len();
        let constid_bba_field = constid_data_offset + offset_of!(ConstIdDataPod, bba_ids);
        let constid_data = ConstIdDataPod {
            known_id_count: 0,
            bba_ids: Self::make_relslice(
                constid_bba_field,
                bba_ids_offset,
                str_offsets.len() as u32,
            ),
        };
        db.append_val(&constid_data);

        let bel_pin_offset = db.buf.len();
        let bel_pin0 = BelPinPod {
            name: ID_I0,
            wire: 0,
            dir: PortType::In as i32,
        };
        db.append_val(&bel_pin0);
        let bel_pin1 = BelPinPod {
            name: ID_O,
            wire: 1,
            dir: PortType::Out as i32,
        };
        db.append_val(&bel_pin1);

        let bel_data_offset = db.buf.len();
        let bel_pins_field = bel_data_offset + offset_of!(BelDataPod, pins);

        let bel = BelDataPod {
            name: ID_LUT0,
            bel_type: ID_LUT6,
            z: 0,
            padding: 0,
            flags: 0,
            site: 0,
            checker_idx: 0,
            pins: Self::make_relslice(bel_pins_field, bel_pin_offset, 2),
            extra_data: Self::null_relptr(),
        };
        db.append_val(&bel);

        let pip_data_offset = db.buf.len();
        let pip = PipDataPod {
            src_wire: 0,
            dst_wire: 1,
            pip_type: 0,
            flags: 0,
            timing_idx: 0,
            extra_data: Self::null_relptr(),
        };
        db.append_val(&pip);

        db.align(4);
        let pip_idx_offset = db.buf.len();
        let pip_idx: i32 = 0;
        db.append_val(&pip_idx);

        let bel_pin_ref0_offset = db.buf.len();
        let bel_pin_ref0 = BelPinRefPod { bel: 0, pin: ID_I0 };
        db.append_val(&bel_pin_ref0);

        let bel_pin_ref1_offset = db.buf.len();
        let bel_pin_ref1 = BelPinRefPod { bel: 0, pin: ID_O };
        db.append_val(&bel_pin_ref1);

        let wire0_offset = db.buf.len();
        let w0_pips_down_field = wire0_offset + offset_of!(TileWireDataPod, pips_downhill);
        let w0_belpins_field = wire0_offset + offset_of!(TileWireDataPod, bel_pins);

        let wire0 = TileWireDataPod {
            name: ID_W0,
            wire_type: ID_LOCAL,
            tile_wire: 0,
            const_value: 0,
            flags: 0,
            timing_idx: 0,
            pips_uphill: Self::empty_relslice(),
            pips_downhill: Self::make_relslice(w0_pips_down_field, pip_idx_offset, 1),
            bel_pins: Self::make_relslice(w0_belpins_field, bel_pin_ref0_offset, 1),
        };
        db.append_val(&wire0);

        let wire1_offset = db.buf.len();
        let w1_pips_up_field = wire1_offset + offset_of!(TileWireDataPod, pips_uphill);
        let w1_belpins_field = wire1_offset + offset_of!(TileWireDataPod, bel_pins);

        let wire1 = TileWireDataPod {
            name: ID_W1,
            wire_type: ID_LOCAL,
            tile_wire: 1,
            const_value: 0,
            flags: 0,
            timing_idx: rc.driven_node_class,
            pips_uphill: Self::make_relslice(w1_pips_up_field, pip_idx_offset, 1),
            pips_downhill: Self::empty_relslice(),
            bel_pins: Self::make_relslice(w1_belpins_field, bel_pin_ref1_offset, 1),
        };
        db.append_val(&wire1);

        let tile_type_offset = db.buf.len();
        let tt_bels_field = tile_type_offset + offset_of!(TileTypePod, bels);
        let tt_wires_field = tile_type_offset + offset_of!(TileTypePod, wires);
        let tt_pips_field = tile_type_offset + offset_of!(TileTypePod, pips);

        let tile_type = TileTypePod {
            type_name: ID_LOGIC,
            bels: Self::make_relslice(tt_bels_field, bel_data_offset, 1),
            wires: Self::make_relslice(tt_wires_field, wire0_offset, 2),
            pips: Self::make_relslice(tt_pips_field, pip_data_offset, 1),
            groups: Self::empty_relslice(),
            extra_data: Self::null_relptr(),
        };
        db.append_val(&tile_type);

        let tile_shape_offset = db.buf.len();
        let tile_routing_shape = TileRoutingShapePod {
            wire_to_node: WireToNodePod::EMPTY,
            timing_index: 0,
        };
        db.append_val(&tile_routing_shape);

        let tile_insts_offset = db.buf.len();
        let tile_name_constids: [i32; 4] = [ID_TILE_0_0, ID_TILE_1_0, ID_TILE_0_1, ID_TILE_1_1];

        for &name_id in &tile_name_constids {
            let inst = TileInstPod {
                name_prefix: name_id,
                tile_type: 0,
                shape: 0,
                extra_data: Self::null_relptr(),
            };
            db.append_val(&inst);
        }

        let tv_zero = Self::tv(0, 0);
        let tv_pip_delay = Self::tv(100, 150);
        let tv_node_delay = Self::tv(50, 75);
        let tv_cell_delay = Self::tv(200, 300);

        let pip_timing_offset = db.buf.len();
        let pip_timing = PipTimingPod {
            int_delay: tv_pip_delay,
            in_cap: tv_zero,
            out_res: rc.pip_out_res,
            flags: 0,
        };
        db.append_val(&pip_timing);

        let node_timing_offset = db.buf.len();
        let node_timing = NodeTimingPod {
            cap: rc.node_cap,
            res: rc.node_res,
            delay: tv_node_delay,
        };
        db.append_val(&node_timing);

        let comb_arc_offset = db.buf.len();
        let comb_arc = CellPinCombArcPod {
            input: ID_I0,
            delay: tv_cell_delay,
        };
        db.append_val(&comb_arc);

        let cell_pin_timing_offset = db.buf.len();
        let cpt_comb_field = cell_pin_timing_offset + offset_of!(CellPinTimingPod, comb_arcs);
        let cell_pin_timing = CellPinTimingPod {
            pin: ID_O,
            flags: 0,
            comb_arcs: Self::make_relslice(cpt_comb_field, comb_arc_offset, 1),
            reg_arcs: Self::empty_relslice(),
        };
        db.append_val(&cell_pin_timing);

        let cell_timing_offset = db.buf.len();
        let ct_pins_field = cell_timing_offset + offset_of!(CellTimingPod, pins);
        let cell_timing = CellTimingPod {
            type_variant: ID_LUT6,
            pins: Self::make_relslice(ct_pins_field, cell_pin_timing_offset, 1),
        };
        db.append_val(&cell_timing);

        let speed_grade_offset = db.buf.len();
        let sg_pip_field = speed_grade_offset + offset_of!(SpeedGradePod, pip_classes);
        let sg_node_field = speed_grade_offset + offset_of!(SpeedGradePod, node_classes);
        let sg_cell_field = speed_grade_offset + offset_of!(SpeedGradePod, cell_types);
        let speed_grade = SpeedGradePod {
            name: ID_DEFAULT,
            pip_classes: Self::make_relslice(sg_pip_field, pip_timing_offset, 1),
            node_classes: Self::make_relslice(sg_node_field, node_timing_offset, 1),
            cell_types: Self::make_relslice(sg_cell_field, cell_timing_offset, 1),
            extra_data: Self::null_relptr(),
        };
        db.append_val(&speed_grade);

        let package_offset =
            (!pads.is_empty()).then(|| db.append_package(&str_offsets, constid_data_offset, pads));

        let ci = chip_info_offset;
        let ci_uarch_field = ci + offset_of!(ChipInfoPod, uarch);
        let ci_name_field = ci + offset_of!(ChipInfoPod, name);
        let ci_gen_field = ci + offset_of!(ChipInfoPod, generator);
        let ci_tile_types_field = ci + offset_of!(ChipInfoPod, tile_types);
        let ci_tile_insts_field = ci + offset_of!(ChipInfoPod, tile_insts);
        let ci_tile_shapes_field = ci + offset_of!(ChipInfoPod, tile_shapes);
        let ci_speed_grades_field = ci + offset_of!(ChipInfoPod, speed_grades);
        let ci_packages_field = ci + offset_of!(ChipInfoPod, packages);

        let chip_info = ChipInfoPod {
            magic: CHIPDB_MAGIC,
            version: FormatVersion::V6 as i32,
            width: 2,
            height: 2,
            uarch: Self::make_relptr(ci_uarch_field, uarch_offset),
            name: Self::make_relptr(ci_name_field, chip_name_offset),
            generator: Self::make_relptr(ci_gen_field, generator_offset),
            tile_types: Self::make_relslice(ci_tile_types_field, tile_type_offset, 1),
            tile_insts: Self::make_relslice(ci_tile_insts_field, tile_insts_offset, 4),
            node_shapes: Self::empty_relslice(),
            tile_shapes: Self::make_relslice(ci_tile_shapes_field, tile_shape_offset, 1),
            packages: match package_offset {
                Some(offset) => Self::make_relslice(ci_packages_field, offset, 1),
                None => Self::empty_relslice(),
            },
            speed_grades: Self::make_relslice(ci_speed_grades_field, speed_grade_offset, 1),
        };
        db.write_at(chip_info_offset, &chip_info);
        let extra_constids_field =
            chip_info_tail_offset + offset_of!(ChipInfoTailPod, extra_constids);
        let chip_info_tail = ChipInfoTailPod {
            extra_constids: Self::make_relptr(extra_constids_field, constid_data_offset),
            extra_data: Self::null_relptr(),
        };
        db.write_at(chip_info_tail_offset, &chip_info_tail);

        let root_relptr: RelPtr<ChipInfoPod> =
            Self::make_relptr(root_relptr_offset, chip_info_offset);
        db.write_at(root_relptr_offset, &root_relptr);

        db.buf
    }
}

/// A 2x2 grid of one "LOGIC" tile type: bel "LUT0" (type "LUT6", pins I0 and O), wires
/// "W0" (on I0) and "W1" (on O), one pip W0 -> W1. Speed grade "DEFAULT", fast/slow ps:
/// pip 100/150, node 50/75, LUT6 I0→O 200/300.
pub fn make_test_chipdb() -> super::ChipDb {
    make_test_chipdb_with_rc(PipRc::default())
}

/// RC terms of the pip class (`out_res`, mOhm) and the node class shared by W0 and W1
/// (`node_res` mOhm, `node_cap` fF) in [`make_test_chipdb_with_rc`].
#[derive(Debug, Clone, Copy, Default)]
pub struct PipRc {
    pub out_res: i32,
    pub node_res: i32,
    pub node_cap: i32,
}

/// [`make_test_chipdb`] with the given RC terms.
pub fn make_test_chipdb_with_rc(rc: PipRc) -> super::ChipDb {
    load(&SyntheticChipDbBuilder::build_minimal(rc))
}

/// [`make_test_chipdb`] with one package bonding a pad to each `(tile, bel)` name pair.
pub fn make_test_chipdb_with_pads(pads: &[(&str, &str)]) -> super::ChipDb {
    load(&SyntheticChipDbBuilder::build_with_pads(pads))
}

/// [`make_test_chipdb`] with the pip W0 -> W1 and the wire W1 timed by `rc`.
pub fn make_test_chipdb_with_wire_rc(rc: SyntheticWireRc) -> super::ChipDb {
    load(&SyntheticChipDbBuilder::build_with_wire_rc(rc))
}

fn load(bytes: &[u8]) -> super::ChipDb {
    match super::ChipDb::from_bytes(bytes) {
        Ok(chipdb) => chipdb,
        Err(err) => panic!("failed to load synthetic chipdb: {err}"),
    }
}
