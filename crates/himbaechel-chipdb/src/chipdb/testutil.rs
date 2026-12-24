//! Synthetic in-memory chipdb blobs for tests (`feature = "test-utils"`).

use std::mem::offset_of;

use indexmap::IndexSet;
use zerocopy::{transmute, FromZeros};

use super::fabric::{int, intern, write_ids, write_root};
use super::pod::{
    BelDataPod, BelPinPod, BelPinRefPod, CellPinCombArcPod, CellPinTimingPod, CellTimingPod,
    ChipInfoPod, NodeTimingPod, PackageInfoPod, PadInfoPod, PipDataPod, PipTimingPod,
    SpeedGradePod, TileInstPod, TileRoutingShapePod, TileTypePod, TileWireDataPod, TimingValue,
};
use super::relwriter::{RelRangeError, RelWriter};
use super::FormatVersion;
use crate::netlist::PortType;

/// The constids of every synthetic database, by their number.
const NAMES: [&str; 13] = [
    "LOGIC", "LUT0", "LUT6", "I0", "W0", "LOCAL", "W1", "TILE_0_0", "TILE_1_0", "TILE_0_1",
    "TILE_1_1", "O", "DEFAULT",
];

pub struct SyntheticChipDbBuilder;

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
            pip_out_res: timing(rc.out_res, rc.out_res),
            driven_node_class: 0,
            node_res: timing(rc.node_res, rc.node_res),
            node_cap: timing(rc.node_cap, rc.node_cap),
        }
    }
}

impl SyntheticWireRc {
    const ZERO_RC: TimingValue = transmute!([0i32; 4]);

    pub const NONE: Self = Self {
        pip_out_res: Self::ZERO_RC,
        driven_node_class: 0,
        node_res: Self::ZERO_RC,
        node_cap: Self::ZERO_RC,
    };
}

fn timing(fast: i32, slow: i32) -> TimingValue {
    TimingValue {
        fast_min: fast,
        fast_max: fast,
        slow_min: slow,
        slow_max: slow,
    }
}

impl SyntheticChipDbBuilder {
    /// The blob behind [`make_test_chipdb_with_rc`]; every string is a `bba_ids` entry
    /// (`known_id_count = 0`).
    pub fn build_minimal(rc: PipRc) -> Vec<u8> {
        Self::build(&[], rc.into())
    }

    /// [`Self::build_minimal`] plus one package whose pads name `(tile, bel)` strings.
    pub fn build_with_pads(pads: &[(&str, &str)]) -> Vec<u8> {
        Self::build(pads, SyntheticWireRc::NONE)
    }

    /// [`Self::build_minimal`] with the pip W0 -> W1 and the wire W1 timed by `rc`.
    pub fn build_with_wire_rc(rc: SyntheticWireRc) -> Vec<u8> {
        Self::build(&[], rc)
    }

    fn build(pads: &[(&str, &str)], rc: SyntheticWireRc) -> Vec<u8> {
        write(pads, rc).expect("a synthetic chip database is below 2 GiB")
    }
}

fn write(pads: &[(&str, &str)], rc: SyntheticWireRc) -> Result<Vec<u8>, RelRangeError> {
    let mut out = RelWriter::new(Vec::new());
    let mut ids = IndexSet::from(NAMES);
    let (chip, tail) = write_root(
        &mut out,
        FormatVersion::V6,
        [2, 2],
        ["test_uarch", "test_chip", "test_gen"],
    )?;
    write_tile_type(&mut out, &mut ids, chip, rc.driven_node_class)?;

    let tiles = ["TILE_0_0", "TILE_1_0", "TILE_0_1", "TILE_1_1"].map(|name| TileInstPod {
        name_prefix: intern(&mut ids, name),
        ..TileInstPod::new_zeroed()
    });
    out.link(chip + offset_of!(ChipInfoPod, tile_insts), &tiles)?;
    let shape = TileRoutingShapePod::new_zeroed();
    out.link(chip + offset_of!(ChipInfoPod, tile_shapes), &[shape])?;

    write_speed_grade(&mut out, &mut ids, chip, rc)?;
    let pad_names: Vec<_> = (0..pads.len()).map(|pad| format!("P{pad}")).collect();
    if !pads.is_empty() {
        write_package(&mut out, &mut ids, chip, pad_names.iter().zip(pads))?;
    }
    write_ids(&mut out, &ids, 0, tail)?;
    Ok(out.into_bytes())
}

fn write_tile_type(
    out: &mut RelWriter,
    ids: &mut IndexSet<&str>,
    chip: usize,
    driven_node_class: i32,
) -> Result<(), RelRangeError> {
    let tile_type = TileTypePod {
        type_name: intern(ids, "LOGIC"),
        ..TileTypePod::new_zeroed()
    };
    let tile_type = out.link(chip + offset_of!(ChipInfoPod, tile_types), &[tile_type])?;
    let bel = BelDataPod {
        name: intern(ids, "LUT0"),
        bel_type: intern(ids, "LUT6"),
        ..BelDataPod::new_zeroed()
    };
    let bel = out.link(tile_type + offset_of!(TileTypePod, bels), &[bel])?;
    let pip = PipDataPod {
        dst_wire: 1,
        ..PipDataPod::new_zeroed()
    };
    out.link(tile_type + offset_of!(TileTypePod, pips), &[pip])?;

    let ends = [
        ("W0", "I0", PortType::In, 0),
        ("W1", "O", PortType::Out, driven_node_class),
    ];
    let pins = [0, 1].map(|wire| BelPinPod {
        name: intern(ids, ends[wire].1),
        wire: int(wire),
        dir: ends[wire].2 as i32,
    });
    out.link(bel + offset_of!(BelDataPod, pins), &pins)?;
    let wires = [0, 1].map(|wire| TileWireDataPod {
        name: intern(ids, ends[wire].0),
        wire_type: intern(ids, "LOCAL"),
        tile_wire: int(wire),
        timing_idx: ends[wire].3,
        ..TileWireDataPod::new_zeroed()
    });
    let source = out.link(tile_type + offset_of!(TileTypePod, wires), &wires)?;
    let driven = source + size_of::<TileWireDataPod>();
    out.link(source + offset_of!(TileWireDataPod, pips_downhill), &[0i32])?;
    out.link(driven + offset_of!(TileWireDataPod, pips_uphill), &[0i32])?;
    for (wire, pin) in [source, driven].into_iter().zip(pins) {
        let pin = BelPinRefPod {
            bel: 0,
            pin: pin.name,
        };
        out.link(wire + offset_of!(TileWireDataPod, bel_pins), &[pin])?;
    }
    Ok(())
}

fn write_speed_grade(
    out: &mut RelWriter,
    ids: &mut IndexSet<&str>,
    chip: usize,
    rc: SyntheticWireRc,
) -> Result<(), RelRangeError> {
    let speed_grade = SpeedGradePod {
        name: intern(ids, "DEFAULT"),
        ..SpeedGradePod::new_zeroed()
    };
    let speed_grade = out.link(chip + offset_of!(ChipInfoPod, speed_grades), &[speed_grade])?;
    let pip = PipTimingPod {
        int_delay: timing(100, 150),
        out_res: rc.pip_out_res,
        ..PipTimingPod::new_zeroed()
    };
    out.link(speed_grade + offset_of!(SpeedGradePod, pip_classes), &[pip])?;
    let node = NodeTimingPod {
        cap: rc.node_cap,
        res: rc.node_res,
        delay: timing(50, 75),
    };
    out.link(
        speed_grade + offset_of!(SpeedGradePod, node_classes),
        &[node],
    )?;
    let cell = CellTimingPod {
        type_variant: intern(ids, "LUT6"),
        ..CellTimingPod::new_zeroed()
    };
    let cell = out.link(speed_grade + offset_of!(SpeedGradePod, cell_types), &[cell])?;
    let pin = CellPinTimingPod {
        pin: intern(ids, "O"),
        ..CellPinTimingPod::new_zeroed()
    };
    let pin = out.link(cell + offset_of!(CellTimingPod, pins), &[pin])?;
    let arc = CellPinCombArcPod {
        input: intern(ids, "I0"),
        delay: timing(200, 300),
    };
    out.link(pin + offset_of!(CellPinTimingPod, comb_arcs), &[arc])?;
    Ok(())
}

fn write_package<'a>(
    out: &mut RelWriter,
    ids: &mut IndexSet<&'a str>,
    chip: usize,
    pads: impl Iterator<Item = (&'a String, &'a (&'a str, &'a str))>,
) -> Result<(), RelRangeError> {
    let name = intern(ids, "PKG");
    let package = PackageInfoPod {
        name,
        ..PackageInfoPod::new_zeroed()
    };
    let package = out.link(chip + offset_of!(ChipInfoPod, packages), &[package])?;
    let pads: Vec<_> = pads
        .map(|(package_pin, (tile, bel))| PadInfoPod {
            package_pin: intern(ids, package_pin),
            tile: intern(ids, tile),
            bel: intern(ids, bel),
            pad_function: name,
            ..PadInfoPod::new_zeroed()
        })
        .collect();
    out.link(package + offset_of!(PackageInfoPod, pads), &pads)?;
    Ok(())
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
