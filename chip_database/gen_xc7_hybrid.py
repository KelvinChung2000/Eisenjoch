"""Generate a hybrid chipdb: real XC7 tiles, wires and PIPs from prjxray with synthetic placeable BELs.

Usage:
    python gen_xc7_hybrid.py <output.bin> \\
        --xray /path/to/prjxray-db/artix7 \\
        --tilegrid /path/to/prjxray-db/artix7/xc7a50t/tilegrid.json \\
        --tileconn /path/to/prjxray-db/artix7/xc7a50t/tileconn.json
"""

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import time
from collections import Counter, defaultdict
from os import path
from pathlib import Path

# himbaechel_dbgen: $EISENJOCH_UPSTREAM, else the third_party/nextpnr submodule.
CPP_NEXTPNR = os.environ.get("EISENJOCH_UPSTREAM") or path.join(
    path.dirname(path.dirname(path.abspath(__file__))), "third_party", "nextpnr"
)
BBASM = path.join(CPP_NEXTPNR, "build", "bba", "bbasm")
sys.path.append(path.join(CPP_NEXTPNR, "himbaechel"))
from himbaechel_dbgen.chip import *

from chip_database.xc7_cell_timing import (
    BEL_ARCS,
    SPEED_GRADE,
    CellArc,
    ClockToQArc,
    CombArc,
    Corners,
    SetupHoldArc,
    cell_timing,
)

HERE = path.dirname(path.abspath(__file__))
ROOT = path.dirname(HERE)
FIXTURES_DIR = path.join(ROOT, "crates", "eisenjoch", "tests", "fixtures")
CHIPDB_DIR = HERE

LUT_INPUTS = 6
N_IO = 2
N_CLK = 2
SLICE_Z_SLOTS = 12
CLOCK_RELAY_LANES = 12
CLOCK_RELAY_DIRS = ("E", "W", "N", "S")
LOGIC_OUTS_PER_INTERFACE = 24
IMUX_PER_INTERFACE = 48
BYP_PER_INTERFACE = 8

BRAM_TILE_TYPES = {"BRAM_L", "BRAM_R"}
DSP_TILE_TYPES = {"DSP_L", "DSP_R"}
BUFG_SITE_TYPES = {"BUFGCTRL"}
BRAM_SITE_TYPES = {
    "RAMB18E1",
    "FIFO18E1",
    "RAMB36E1",
    "FIFO36E1",
    "RAMBFIFO36E1",
}
DSP_SITE_TYPES = {"DSP48E1"}
CLOCKING_SITE_TYPES = {
    "BUFHCE",
    "BUFIO",
    "BUFR",
    "BUFMRCE",
    "MMCME2_ADV",
    "PLLE2_ADV",
    "IDELAYCTRL",
}
SERDES_SITE_TYPES = {
    "IDELAYE2",
    "ILOGICE3",
    "OLOGICE3",
}
CONFIG_SITE_TYPES = {
    "BSCAN",
    "CAPTURE",
    "DCIRESET",
    "FRAME_ECC",
    "ICAP",
    "STARTUP",
    "USR_ACCESS",
    "XADC",
}
IMPORTANT_SITE_TYPES = (
    BRAM_SITE_TYPES
    | DSP_SITE_TYPES
    | CLOCKING_SITE_TYPES
    | SERDES_SITE_TYPES
    | CONFIG_SITE_TYPES
)

VECTOR_PIN_PREFIXES = (
    "ADDRARDADDR",
    "ADDRBWRADDR",
    "ADDRATIEHIGH",
    "ADDRBTIEHIGH",
    "ALUMODE",
    "A",
    "ACIN",
    "ACOUT",
    "B",
    "BCIN",
    "BCOUT",
    "C",
    "CARRYOUT",
    "CASCADEINA",
    "CASCADEINB",
    "CASCADEOUTA",
    "CASCADEOUTB",
    "DIADI",
    "DIBDI",
    "DIPADIP",
    "DIPBDIP",
    "DOADO",
    "DOBDO",
    "DOPADOP",
    "DOPBDOP",
    "DI",
    "DO",
    "DADDR",
    "INMODE",
    "OPMODE",
    "P",
    "PATTERN",
    "PCIN",
    "PCOUT",
    "RDADDR",
    "RDCOUNT",
    "TESTIN",
    "WEA",
    "WEBWE",
    "WRADDR",
    "WRCOUNT",
)


def _input_hash(script_path, xray, tilegrid_path, tileconn_path, size):
    """SHA-256 over this script + key input files + parameters."""
    h = hashlib.sha256()
    for fpath in (script_path, tilegrid_path, tileconn_path):
        with open(fpath, "rb") as f:
            h.update(f.read())
    h.update((size or "full").encode())
    return h.hexdigest()


def _load_json_if_path(value):
    if isinstance(value, (str, os.PathLike)):
        with open(value) as f:
            return json.load(f)
    return value


def _is_cached(output_bin, expected_hash):
    hash_path = output_bin + ".hash"
    if not path.exists(output_bin) or not path.exists(hash_path):
        return False
    with open(hash_path) as f:
        return f.read().strip() == expected_hash


def _save_hash(output_bin, content_hash):
    hash_path = output_bin + ".hash"
    with open(hash_path, "w") as f:
        f.write(content_hash + "\n")


def load_tile_type_json(xray_root, name):
    fpath = path.join(xray_root, f"tile_type_{name}.json")
    if not path.exists(fpath):
        return None
    with open(fpath) as f:
        return json.load(f)


def _xray_bool(value):
    """prjxray stores some booleans as "0"/"1" strings and others as ints."""
    if isinstance(value, bool):
        return value
    if isinstance(value, int):
        return value != 0
    if isinstance(value, str):
        return value.strip() not in ("", "0", "false", "False")
    return False


_SHORT_SPAN_LENGTHS = (1, 2, 4, 6)
# The digits after the directional prefix are the span length in tiles.
_SHORT_SPAN_PREFIXES = (
    "EE",
    "WW",
    "NN",
    "SS",
    "NE",
    "NW",
    "SE",
    "SW",
    "EL",
    "ER",
    "NL",
    "NR",
    "SL",
    "SR",
    "WL",
    "WR",
)


def _span_length_from_wire(wname):
    """Span length in tiles of a prjxray routing wire, or None for non-span wires."""
    if wname.startswith("LVB"):
        return 18
    if wname.startswith("LV"):
        return 18
    if wname.startswith("LH"):
        return 12
    for p in _SHORT_SPAN_PREFIXES:
        if wname.startswith(p):
            rest = wname[len(p) :]
            if rest and rest[0].isdigit():
                n = 0
                i = 0
                while i < len(rest) and rest[i].isdigit():
                    n = n * 10 + int(rest[i])
                    i += 1
                if n in _SHORT_SPAN_LENGTHS:
                    return n
            return None
    return None


def _pip_timing_class(src_wire, dst_wire, is_pseudo=False, is_pass_transistor=False):
    """Timing class for a PIP: span wires are cheap so A* prefers them, while
    internal switch-matrix muxes are expensive so A* avoids deep mux nesting.
    """
    if is_pass_transistor:
        return "PASS"
    if is_pseudo:
        return "PSEUDO"
    d = dst_wire
    span = _span_length_from_wire(d)
    if span is not None:
        return f"SPAN{span}"
    if "IMUX" in d or "LOGIC_OUTS" in d or "BYP" in d or "CLK" in d:
        return "DELIVER"
    return "MUX"


def _wire_type_from_xray_name(wname):
    """Assign coarse nextpnr wire classes while preserving prjxray wire names."""
    upper = wname.upper()
    if "BUFG" in upper:
        return "BUFG"
    if "GCLK" in upper:
        return "GCLK"
    if "HCLK" in upper:
        return "HCLK"
    if "CLK" in upper and "LOGIC" not in upper:
        return "CLK"
    return "ROUTING"


def add_slice_bels(tt, site_data, z_offset, dff_copies=1, include_latches=True):
    """Replace one SLICEL/SLICEM site with synthetic LUT6/DFF/DLATCH BELs on its real site pin wires."""
    pins = site_data["site_pins"]
    ff_type = "DFF"

    a1_wire = pins["A1"]["wire"]
    site_wire_prefix = a1_wire[: a1_wire.rfind("A1")]

    for i, letter in enumerate("ABCD"):
        z = z_offset + i * (1 + dff_copies + int(include_latches))

        lut = tt.create_bel(f"{site_wire_prefix}{letter}_LUT", "LUT6", z=z)
        for j in range(LUT_INPUTS):
            pin_name = f"{letter}{j + 1}"
            tt.add_bel_pin(lut, f"I[{j}]", pins[pin_name]["wire"], PinType.INPUT)
        tt.add_bel_pin(lut, "F", pins[letter]["wire"], PinType.OUTPUT)

        for copy_idx in range(dff_copies):
            suffix = "_FF" if dff_copies == 1 else f"_FF{copy_idx}"
            ff = tt.create_bel(
                f"{site_wire_prefix}{letter}{suffix}", ff_type, z=z + 1 + copy_idx
            )
            tt.add_bel_pin(ff, "D", pins[f"{letter}X"]["wire"], PinType.INPUT)
            tt.add_bel_pin(ff, "CLK", pins["CLK"]["wire"], PinType.INPUT)
            tt.add_bel_pin(ff, "Q", pins[f"{letter}Q"]["wire"], PinType.OUTPUT)

        if include_latches:
            latch = tt.create_bel(
                f"{site_wire_prefix}{letter}_LATCH", "DLATCH", z=z + 1 + dff_copies
            )
            tt.add_bel_pin(latch, "D", pins[f"{letter}X"]["wire"], PinType.INPUT)
            tt.add_bel_pin(latch, "G", pins["CLK"]["wire"], PinType.INPUT)
            tt.add_bel_pin(latch, "Q", pins[f"{letter}Q"]["wire"], PinType.OUTPUT)

        tt.create_pip(pins[letter]["wire"], pins[f"{letter}X"]["wire"])

    for letter in "ABCD":
        for j in range(1, LUT_INPUTS + 1):
            tt.create_pip("GND", pins[f"{letter}{j}"]["wire"])
            tt.create_pip("VCC", pins[f"{letter}{j}"]["wire"])
        tt.create_pip("GND", pins[f"{letter}X"]["wire"])
        tt.create_pip("VCC", pins[f"{letter}X"]["wire"])
    tt.create_pip("GND", pins["CLK"]["wire"])
    tt.create_pip("VCC", pins["CLK"]["wire"])


def _infer_pin_dir(site_type, pin_name):
    """Best-effort BRAM/DSP site pin direction; prjxray gives each pin's wire but not its direction."""
    pin = pin_name.upper()
    st = site_type.upper()

    if st in {"BUFHCE", "BUFIO", "BUFR", "BUFMRCE"}:
        return PinType.OUTPUT if pin == "O" else PinType.INPUT

    if st in {"MMCME2_ADV", "PLLE2_ADV"}:
        clocking_out_prefixes = ("CLKFBOUT", "CLKOUT", "DO", "DRDY", "LOCKED", "PSDONE")
        return (
            PinType.OUTPUT if pin.startswith(clocking_out_prefixes) else PinType.INPUT
        )

    if st == "IDELAYCTRL":
        return PinType.OUTPUT if pin == "RDY" else PinType.INPUT

    if st in {"IDELAYE2", "ILOGICE3", "OLOGICE3"}:
        serdes_out_prefixes = (
            "CNTVALUEOUT",
            "DATAOUT",
            "DDLY",
            "OFB",
            "OQ",
            "SHIFTOUT",
        )
        return PinType.OUTPUT if pin.startswith(serdes_out_prefixes) else PinType.INPUT

    if st.startswith("DSP48"):
        dsp_out_prefixes = (
            "ACOUT",
            "BCOUT",
            "CARRYCASCOUT",
            "CARRYOUT",
            "MULTSIGNOUT",
            "OVERFLOW",
            "P",
            "PATTERNBDETECT",
            "PATTERNDETECT",
            "PCOUT",
            "UNDERFLOW",
            "XOROUT",
        )
        return PinType.OUTPUT if pin.startswith(dsp_out_prefixes) else PinType.INPUT

    if any(st.startswith(prefix) for prefix in ("RAMB", "FIFO")):
        bram_out_prefixes = (
            "CASCADEOUT",
            "DBITERR",
            "DO",
            "DOP",
            "ECCPARITY",
            "RDADDRECC",
            "SBITERR",
        )
        return PinType.OUTPUT if pin.startswith(bram_out_prefixes) else PinType.INPUT

    return PinType.INPUT


def _site_bel_types(site_type):
    """prjxray names the 36K BRAM site RAMBFIFO36E1; also expose the RAMB/FIFO names netlists use."""
    if site_type == "RAMBFIFO36E1":
        return ("RAMBFIFO36E1", "RAMB36E1", "FIFO36E1")
    if site_type in {"RAMB18E1", "FIFO18E1"}:
        return ("RAMB18E1", "FIFO18E1")
    return (site_type,)


def _logical_pin_names(pin_name):
    """Return raw and Yosys-style bracketed names for vector site pins."""
    names = [pin_name]
    match = re.fullmatch(r"([A-Z_]+?)([LU]?)([0-9]+)", pin_name.upper())
    if not match:
        return names

    base, half, index = match.groups()
    if base not in VECTOR_PIN_PREFIXES:
        return names

    bracketed = f"{base}[{index}]"
    if bracketed not in names:
        names.append(bracketed)
    if half:
        half_name = f"{base}{half}[{index}]"
        if half_name not in names:
            names.append(half_name)
    return names


def add_site_bel(tt, site_data, z, bel_type=None, name_suffix=None):
    """Expose one prjxray site as a placeable BEL on its tile wires.

    Overlapping BRAM 18K/36K aliases are not modelled as mutually exclusive.
    """
    site_type = site_data["type"]
    pins = site_data.get("site_pins", {})
    bel_type = bel_type or site_type
    bel_name = site_data["name"]
    if name_suffix:
        bel_name = f"{bel_name}_{name_suffix}"
    bel = tt.create_bel(bel_name, bel_type, z=z)

    seen_pins = set()
    for pin_name, pin_data in sorted(pins.items()):
        if pin_data is None:
            continue
        wire = pin_data["wire"]
        direction = _infer_pin_dir(site_type, pin_name)
        for logical_name in _logical_pin_names(pin_name):
            if logical_name in seen_pins:
                continue
            seen_pins.add(logical_name)
            tt.add_bel_pin(bel, logical_name, wire, direction)

    return bel


def add_bufg_bel(tt, site_data, z):
    """Expose a real BUFGCTRL site as the BUFG primitive Yosys emits."""
    pins = site_data.get("site_pins", {})
    in_pin = "I" if "I" in pins else "I0" if "I0" in pins else None
    out_pin = "O" if "O" in pins else None
    if in_pin is None or out_pin is None:
        raise RuntimeError(
            f"BUFGCTRL site {site_data.get('name')} is missing an I/I0 or O pin"
        )

    bel = tt.create_bel(site_data["name"], "BUFG", z=z)
    tt.add_bel_pin(bel, "I", pins[in_pin]["wire"], PinType.INPUT)
    tt.add_bel_pin(bel, "O", pins[out_pin]["wire"], PinType.OUTPUT)
    return bel


def create_tile_from_xray(chip, xray_root, xc7_type, tc_wires, stats=None):
    """Create a tile type from prjxray wires and PIPs plus tileconn wires.

    Returns (tile_type, xray data or None, created wire names).
    """
    data = load_tile_type_json(xray_root, xc7_type)
    tt = chip.create_tile_type(xc7_type)
    created = set()

    if data:
        for wname in data.get("wires", {}):
            tt.create_wire(wname, _wire_type_from_xray_name(wname))
            created.add(wname)

    for wname in tc_wires:
        if wname not in created:
            tt.create_wire(wname, "ROUTING")
            created.add(wname)

    if data:
        for pdata in data.get("pips", {}).values():
            src, dst = pdata["src_wire"], pdata["dst_wire"]
            if src not in created or dst not in created:
                continue
            is_pseudo = _xray_bool(pdata.get("is_pseudo", 0))
            is_pass = _xray_bool(pdata.get("is_pass_transistor", 0))
            is_directional = _xray_bool(pdata.get("is_directional", 1))
            tc = _pip_timing_class(
                src, dst, is_pseudo=is_pseudo, is_pass_transistor=is_pass
            )
            tt.create_pip(src, dst, timing_class=tc)
            if not is_directional:
                tt.create_pip(dst, src, timing_class=tc)
            if stats is not None:
                stats["total"] += 1
                if not is_directional:
                    stats["bidi"] += 1
                if is_pseudo:
                    stats["pseudo"] += 1
                if is_pass:
                    stats["pass_tx"] += 1
                classes = stats.setdefault("by_class", Counter())
                classes[tc] += 1

    if "GND" not in created:
        tt.create_wire("GND", "GND", const_value="GND")
    if "VCC" not in created:
        tt.create_wire("VCC", "VCC", const_value="VCC")

    return tt, data, created


def create_io_tile(chip, xray, side="L"):
    """IO tile: synthetic IOB BELs on the real prjxray IO_INT_INTERFACE_L and _R wires and PIPs.

    ``side`` only picks the tile-type name ("L"/"R" -> IO_L/IO_R, "W"/"E" -> IOB_W/IOB_E),
    so per-tile-type lookups such as lookahead representatives see the two edges apart.
    """
    suffix = {
        "L": "IO_L",
        "R": "IO_R",
        "W": "IOB_W",
        "E": "IOB_E",
    }.get(side, "IOB")
    tt = chip.create_tile_type(suffix)

    for i in range(N_IO):
        tt.create_wire(f"IO{i}_T", "IO_T")
        tt.create_wire(f"IO{i}_I", "IO_I")
        tt.create_wire(f"IO{i}_O", "IO_O")
        tt.create_wire(f"IO{i}_PAD", "IO_PAD")

    for i in range(N_IO):
        io = tt.create_bel(f"IO{i}", "IOB", z=i)
        tt.add_bel_pin(io, "I", f"IO{i}_I", PinType.INPUT)
        tt.add_bel_pin(io, "T", f"IO{i}_T", PinType.INPUT)
        tt.add_bel_pin(io, "O", f"IO{i}_O", PinType.OUTPUT)
        tt.add_bel_pin(io, "PAD", f"IO{i}_PAD", PinType.INOUT)

    # Any IO pad can drive any clock lane; one PIP stands in for XC7's CMT/CLK_HROW path.
    for c in range(N_CLK):
        tt.create_wire(f"GCLK{c}_OUT", "GCLK")
        for i in range(N_IO):
            tt.create_pip(f"IO{i}_O", f"GCLK{c}_OUT")

    # IO_INT_INTERFACE_L and _R share most wire names; the tile takes their union.
    iface_wires = set()
    for iface_type in ("IO_INT_INTERFACE_L", "IO_INT_INTERFACE_R"):
        data = load_tile_type_json(xray, iface_type)
        if data is None:
            raise RuntimeError(f"missing prjxray tile type JSON for {iface_type}")
        for wname in data.get("wires", {}):
            if wname in iface_wires:
                continue
            tt.create_wire(wname, _wire_type_from_xray_name(wname))
            iface_wires.add(wname)
        for pdata in data.get("pips", {}).values():
            src = pdata["src_wire"]
            dst = pdata["dst_wire"]
            if src not in iface_wires or dst not in iface_wires:
                continue
            is_pseudo = _xray_bool(pdata.get("is_pseudo", 0))
            is_pass = _xray_bool(pdata.get("is_pass_transistor", 0))
            is_directional = _xray_bool(pdata.get("is_directional", 1))
            tc = _pip_timing_class(
                src, dst, is_pseudo=is_pseudo, is_pass_transistor=is_pass
            )
            tt.create_pip(src, dst, timing_class=tc)
            if not is_directional:
                tt.create_pip(dst, src, timing_class=tc)

    # Pads reach the fabric through LOGIC_OUTS and are fed from IMUX (I) and BYP (T):
    # only fabric-sink wires are reachable from the span network.
    for i in range(N_IO):
        logic_out = i % LOGIC_OUTS_PER_INTERFACE
        logic_out_l_buffered = f"INT_INTERFACE_LOGIC_OUTS_L_B{logic_out}"
        logic_out_buffered = f"INT_INTERFACE_LOGIC_OUTS_B{logic_out}"
        # The unbuffered LOGIC_OUTS wires tileconn straight to the neighbour composite;
        # the buffered path is a two-hop in-tile chain that beam search cannot rank.
        logic_out_l_direct = f"INT_INTERFACE_LOGIC_OUTS_L{logic_out}"
        logic_out_direct = f"INT_INTERFACE_LOGIC_OUTS{logic_out}"
        imux = f"INT_INTERFACE_IMUX{i % IMUX_PER_INTERFACE}"
        byp = f"INT_INTERFACE_BYP{i % BYP_PER_INTERFACE}"
        tt.create_pip(f"IO{i}_O", logic_out_l_buffered, timing_class="DELIVER")
        tt.create_pip(f"IO{i}_O", logic_out_buffered, timing_class="DELIVER")
        if logic_out_l_direct in iface_wires:
            tt.create_pip(f"IO{i}_O", logic_out_l_direct, timing_class="DELIVER")
        if logic_out_direct in iface_wires:
            tt.create_pip(f"IO{i}_O", logic_out_direct, timing_class="DELIVER")
        tt.create_pip(imux, f"IO{i}_I", timing_class="DELIVER")
        tt.create_pip(byp, f"IO{i}_T", timing_class="DELIVER")

    # Clock relay meshes: OUT carries BUFG->CLB distribution through the IO column,
    # IN lets IO pads reach BUFG_I. Wire names match the CLB composite.
    for c in range(CLOCK_RELAY_LANES):
        for mesh_side in ("OUT", "IN"):
            dirs = [f"CLK_RELAY_{mesh_side}_{c}_{d}" for d in CLOCK_RELAY_DIRS]
            for wname in dirs:
                tt.create_wire(wname, "GCLK")
            for i, src in enumerate(dirs):
                for j, dst in enumerate(dirs):
                    if i != j:
                        tt.create_pip(src, dst)
            if mesh_side == "IN":
                for i in range(N_IO):
                    for wname in dirs:
                        tt.create_pip(f"IO{i}_O", wname)

    tt.create_wire("GND", "GND", const_value="GND")
    tt.create_wire("VCC", "VCC", const_value="VCC")
    for i in range(N_IO):
        tt.create_pip("GND", f"IO{i}_T")
        tt.create_pip("VCC", f"IO{i}_T")
        tt.create_pip("GND", f"IO{i}_I")
        tt.create_pip("VCC", f"IO{i}_I")
    tt.create_group("SWITCHBOX", "SWITCHBOX")
    return tt, iface_wires


def create_null_tile(chip):
    tt = chip.create_tile_type("NULL")
    tt.create_wire("GND", "GND", const_value="GND")
    tt.create_wire("VCC", "VCC", const_value="VCC")
    gnd = tt.create_bel("GND_DRV", "GND_DRV", z=0)
    tt.add_bel_pin(gnd, "GND", "GND", PinType.OUTPUT)
    vcc = tt.create_bel("VCC_DRV", "VCC_DRV", z=1)
    tt.add_bel_pin(vcc, "VCC", "VCC", PinType.OUTPUT)
    return tt


NOTIONAL_BUFFERS = {"BUFHCE", "BUFIO", "BUFR", "BUFMRCE"}


def _bel_pins(chip, bel_types: set[str]) -> dict[str, set[str]]:
    names = {index: name for name, index in chip.strs.strs.items()}
    pins: dict[str, set[str]] = {}
    for tile_type in chip.tile_types:
        for bel in tile_type.bels:
            bel_type = names[bel.bel_type.index]
            if bel_type not in bel_types:
                continue
            bel_pins = {names[pin.name.index] for pin in bel.pins}
            if pins.setdefault(bel_type, bel_pins) != bel_pins:
                raise RuntimeError(
                    f"BEL {bel_type} has pin sets {sorted(pins[bel_type])} and {sorted(bel_pins)}"
                )
    if pins.keys() != bel_types:
        raise RuntimeError(
            f"BEL types {sorted(bel_types - pins.keys())} have no BEL in any tile"
        )
    return pins


def _timing_value(corners: Corners) -> TimingValue:
    value = TimingValue()
    value.fast_min = corners.fast_min
    value.fast_max = corners.fast_max
    value.slow_min = corners.slow_min
    value.slow_max = corners.slow_max
    return value


def _add_cell_arc(variant, arc: CellArc) -> None:
    match arc:
        case CombArc():
            variant.add_comb_arc(arc.from_pin, arc.to_pin, _timing_value(arc.delay))
        case ClockToQArc():
            variant.add_clock_out(
                arc.clock, arc.output, ClockEdge.RISING, _timing_value(arc.delay)
            )
        case SetupHoldArc():
            variant.add_setup_hold(
                arc.clock,
                arc.input,
                ClockEdge.RISING,
                _timing_value(arc.setup),
                _timing_value(arc.hold),
            )


def generate_xc7_hybrid(
    output_bba,
    xray,
    tilegrid_path,
    tileconn_path,
    size=None,
    chip_name="xc7_hybrid",
    device_name="XC7A50T",
    include_bufg=False,
    synthetic_tile_builders=None,
    synthetic_tileconn=None,
    direct_tileconn_types=None,
):
    """Generate the hybrid chipdb BBA file."""
    tilegrid = _load_json_if_path(tilegrid_path)
    tileconn = _load_json_if_path(tileconn_path)
    if synthetic_tileconn:
        tileconn = list(tileconn) + list(synthetic_tileconn)
    synthetic_tile_builders = synthetic_tile_builders or {}
    direct_tileconn_types = set(direct_tileconn_types or ())

    if size:
        parts = size.lower().split("x")
        X = int(parts[0])
        Y = int(parts[1]) if len(parts) > 1 else X
    else:
        max_x = max_y = 0
        for tdata in tilegrid.values():
            max_x = max(max_x, tdata["grid_x"])
            max_y = max(max_y, tdata["grid_y"])
        X = max_x + 1
        Y = max_y + 1

    print(f"Grid: {X}x{Y}")

    xc7_grid = {}
    for tdata in tilegrid.values():
        x, y = tdata["grid_x"], tdata["grid_y"]
        xc7_grid[(x, y)] = tdata["type"]

    int_types = {"INT_L", "INT_R"}
    io_types = {
        "LIOB33",
        "RIOB33",
        "LIOB33_SING",
        "RIOB33_SING",
        "IOB",
        "IOB_W",
        "IOB_E",
    }
    left_io = {"LIOB33", "LIOB33_SING"}
    right_io = {"RIOB33", "RIOB33_SING"}
    clb_types = {"CLBLL_L", "CLBLL_R", "CLBLM_L", "CLBLM_R", "CLB"}

    tc_wire_sets = defaultdict(set)
    for conn in tileconn:
        a_type, b_type = conn["tile_types"]
        for wa, wb in conn["wire_pairs"]:
            tc_wire_sets[a_type].add(wa)
            tc_wire_sets[b_type].add(wb)

    ch = Chip(chip_name, device_name, X, Y)
    ch.strs.read_constids(path.join(FIXTURES_DIR, "constids.inc"))
    ch.read_gfxids(path.join(FIXTURES_DIR, "gfxids.inc"))

    # The interface wire sets feed the synthetic IOB<->composite tileconn below.
    _, io_l_iface = create_io_tile(ch, xray, side="L")
    _, io_r_iface = create_io_tile(ch, xray, side="R")
    _, iob_w_iface = create_io_tile(ch, xray, side="W")
    _, iob_e_iface = create_io_tile(ch, xray, side="E")
    create_null_tile(ch)

    synthetic_types = set(synthetic_tile_builders)
    all_xc7_types = sorted(
        set(xc7_grid.values()) - {"NULL"} - io_types - synthetic_types
    )

    tile_wire_sets = {}
    _io_clock_relay_wires = {
        f"CLK_RELAY_{side}_{c}_{d}"
        for side in ("OUT", "IN")
        for c in range(CLOCK_RELAY_LANES)
        for d in CLOCK_RELAY_DIRS
    }
    tile_wire_sets["IOB_W"] = set(_io_clock_relay_wires) | set(iob_w_iface)
    tile_wire_sets["IOB_E"] = set(_io_clock_relay_wires) | set(iob_e_iface)
    tile_wire_sets["IO_L"] = set(_io_clock_relay_wires) | set(io_l_iface)
    tile_wire_sets["IO_R"] = set(_io_clock_relay_wires) | set(io_r_iface)
    bels_per_type = {}
    bel_capacity = Counter()
    bel_types_created = set()

    pip_stats = {
        "total": 0,
        "bidi": 0,
        "pseudo": 0,
        "pass_tx": 0,
        "by_class": Counter(),
    }
    composite_infos = {}
    for synthetic_type, builder in sorted(synthetic_tile_builders.items()):
        info = builder(ch)
        composite_infos[synthetic_type] = info
        tile_wire_sets[synthetic_type] = set(info.get("wire_set", set()))
        bels_per_type[synthetic_type] = Counter(info.get("bel_counts", Counter()))
        bel_capacity.update(bels_per_type[synthetic_type])
        bel_types_created.update(info.get("bel_types", set()))
        sub = info.get("pip_stats")
        if sub:
            for key in ("total", "bidi", "pseudo", "pass_tx"):
                pip_stats[key] += sub.get(key, 0)
            sub_classes = sub.get("by_class")
            if sub_classes:
                pip_stats["by_class"].update(sub_classes)

    for xc7_type in all_xc7_types:
        tc_wires = tc_wire_sets.get(xc7_type, set())
        tt, data, created_wires = create_tile_from_xray(
            ch,
            xray,
            xc7_type,
            tc_wires,
            stats=pip_stats,
        )
        tile_wire_sets[xc7_type] = created_wires

        if xc7_type in clb_types and data:
            for idx, site in enumerate(data.get("sites", [])):
                if site.get("type") in ("SLICEL", "SLICEM"):
                    add_slice_bels(tt, site, z_offset=idx * SLICE_Z_SLOTS)
                    bel_capacity["LUT6"] += 4
                    bel_capacity["DFF"] += 4
                    bel_types_created.update(("LUT6", "DFF", "DLATCH"))

        if data:
            z = 0
            for site in data.get("sites", []):
                st = site.get("type")
                if st in IMPORTANT_SITE_TYPES:
                    for bel_type in _site_bel_types(st):
                        suffix = bel_type if bel_type != st else st
                        add_site_bel(tt, site, z, bel_type=bel_type, name_suffix=suffix)
                        z += 1
                        bel_capacity[bel_type] += 1
                        bel_types_created.add(bel_type)

        if include_bufg and data:
            z = 0
            for site in data.get("sites", []):
                if site.get("type") in BUFG_SITE_TYPES:
                    add_bufg_bel(tt, site, z)
                    z += 1
                    bel_capacity["BUFG"] += 1
                    bel_types_created.add("BUFG")

    bels_per_type.update({xc7_type: Counter() for xc7_type in all_xc7_types})
    for xc7_type in all_xc7_types:
        data = load_tile_type_json(xray, xc7_type)
        if not data:
            continue
        for site in data.get("sites", []):
            st = site.get("type")
            if st in ("SLICEL", "SLICEM"):
                bels_per_type[xc7_type]["LUT6"] += 4
                bels_per_type[xc7_type]["DFF"] += 4
            elif st in IMPORTANT_SITE_TYPES:
                for bel_type in _site_bel_types(st):
                    bels_per_type[xc7_type][bel_type] += 1
            elif include_bufg and st in BUFG_SITE_TYPES:
                bels_per_type[xc7_type]["BUFG"] += 1
    print(
        f"Created {len(all_xc7_types)} tile types from prjxray"
        f" and {len(synthetic_types)} synthetic tile types"
    )

    n_int = n_clb = n_io = n_routing = n_null = 0
    for y in range(Y):
        for x in range(X):
            xc7_type = xc7_grid.get((x, y), "NULL")
            if xc7_type in ("IOB_W", "IOB_E"):
                ch.set_tile_type(x, y, xc7_type)
                n_io += 1
            elif xc7_type in left_io:
                ch.set_tile_type(x, y, "IO_L")
                n_io += 1
            elif xc7_type in right_io:
                ch.set_tile_type(x, y, "IO_R")
                n_io += 1
            elif xc7_type in tile_wire_sets:
                ch.set_tile_type(x, y, xc7_type)
                if xc7_type in int_types:
                    n_int += 1
                elif xc7_type in clb_types:
                    n_clb += 1
                else:
                    n_routing += 1
            else:
                ch.set_tile_type(x, y, "NULL")
                n_null += 1

    total_caps = Counter()
    for y in range(Y):
        for x in range(X):
            xc7_type = xc7_grid.get((x, y), "NULL")
            if xc7_type in bels_per_type:
                for bel_type, count in bels_per_type[xc7_type].items():
                    total_caps[bel_type] += count
    print(
        f"Tile assignment: {n_int} INT, {n_clb} CLB, {n_io} IO, {n_routing} routing, {n_null} NULL"
    )
    capacity_parts = [
        f"~{total_caps['LUT6']} LUT6s",
        f"~{total_caps['DFF']} DFFs",
        f"~{total_caps['DSP48E1']} DSP48E1s",
        f"~{total_caps['RAMB18E1']} RAMB18E1s",
        f"~{total_caps['RAMB36E1']} RAMB36E1s",
        f"~{total_caps['FIFO18E1']} FIFO18E1s",
        f"~{total_caps['FIFO36E1']} FIFO36E1s",
    ]
    if include_bufg:
        capacity_parts.append(f"~{total_caps['BUFG']} BUFGs")
    for bel_type in sorted(total_caps):
        if bel_type not in {
            "LUT6",
            "DFF",
            "DSP48E1",
            "RAMB18E1",
            "RAMB36E1",
            "FIFO18E1",
            "FIFO36E1",
            "BUFG",
        }:
            capacity_parts.append(f"~{total_caps[bel_type]} {bel_type}s")
    print("Capacity: " + ", ".join(capacity_parts))

    print("Creating inter-tile routing nodes from tileconn...")

    tiles_by_xc7_type = defaultdict(list)
    for (x, y), ttype in xc7_grid.items():
        tiles_by_xc7_type[ttype].append((x, y))

    int_l_data = load_tile_type_json(xray, "INT_L")
    int_r_data = load_tile_type_json(xray, "INT_R")
    int_l_wires = set(int_l_data["wires"].keys()) if int_l_data else set()
    int_r_wires = set(int_r_data["wires"].keys()) if int_r_data else set()

    wire_sets = dict(tc_wire_sets)
    wire_sets["INT_L"] = int_l_wires | tc_wire_sets.get("INT_L", set())
    wire_sets["INT_R"] = int_r_wires | tc_wire_sets.get("INT_R", set())
    for ct in clb_types:
        clb_data = load_tile_type_json(xray, ct)
        if clb_data:
            wire_sets[ct] = set(clb_data["wires"].keys()) | tc_wire_sets.get(ct, set())
        else:
            wire_sets[ct] = tc_wire_sets.get(ct, set())

    # With BUFG every tile type is a node endpoint so clocking tiles follow tileconn;
    # otherwise only INT and placed-resource tiles are.
    if include_bufg:
        wire_sets = {xc7_type: set(wires) for xc7_type, wires in tile_wire_sets.items()}
        modeled_types = set(tile_wire_sets)
    else:
        modeled_types = (
            int_types | clb_types | BRAM_TILE_TYPES | DSP_TILE_TYPES
        ) & set(tile_wire_sets)
    modeled_types -= direct_tileconn_types

    tc_adj = defaultdict(list)
    for conn in tileconn:
        a_type = conn["tile_types"][0]
        b_type = conn["tile_types"][1]
        dx = conn.get("grid_deltas", [0, 0])[0]
        dy = conn.get("grid_deltas", [0, 0])[1]
        for wa, wb in conn["wire_pairs"]:
            tc_adj[(a_type, wa)].append((b_type, wb, dx, dy))
            tc_adj[(b_type, wb)].append((a_type, wa, -dx, -dy))

    wire_parent = {}

    def uf_find(key):
        while wire_parent[key] != key:
            wire_parent[key] = wire_parent[wire_parent[key]]
            key = wire_parent[key]
        return key

    def uf_union(a, b):
        ra, rb = uf_find(a), uf_find(b)
        if ra != rb:
            wire_parent[ra] = rb

    for tile_type in sorted(modeled_types):
        tile_wires = wire_sets.get(tile_type, set())
        for tx, ty in tiles_by_xc7_type.get(tile_type, []):
            if 0 <= tx < X and 0 <= ty < Y:
                for w in tile_wires:
                    wire_parent[(tx, ty, w)] = (tx, ty, w)

    # Union modeled wires reachable through intermediate tile types (VBRK, INT_FEEDTHRU, ...).
    processed_starts = set()

    for start_type in sorted(modeled_types):
        start_wires = wire_sets.get(start_type, set())
        for sx, sy in tiles_by_xc7_type.get(start_type, []):
            if not (0 <= sx < X and 0 <= sy < Y):
                continue
            for start_wire in start_wires:
                start_key = (sx, sy, start_wire)
                if start_key in processed_starts:
                    continue
                processed_starts.add(start_key)

                frontier = [(sx, sy, start_type, start_wire)]
                visited = {(sx, sy, start_wire)}

                while frontier:
                    next_frontier = []
                    for cx, cy, ctype, cwire in frontier:
                        for ntype, nwire, ddx, ddy in tc_adj[(ctype, cwire)]:
                            nx, ny = cx + ddx, cy + ddy
                            nkey = (nx, ny, nwire)
                            if nkey in visited:
                                continue
                            if not (0 <= nx < X and 0 <= ny < Y):
                                continue
                            if xc7_grid.get((nx, ny)) != ntype:
                                continue
                            visited.add(nkey)
                            if ntype in modeled_types and nwire in wire_sets.get(
                                ntype, set()
                            ):
                                uf_union(start_key, nkey)
                                processed_starts.add(nkey)
                            next_frontier.append((nx, ny, ntype, nwire))
                    frontier = next_frontier

    # NULL CMT columns (x=7,8 on xc7a50t) cut the IO-side INT tiles off the fabric:
    # union each isolated INT tile's wires with the nearest connected INT tile of its type.
    clb_adjacent_int_cols = set()
    for (x, y), t in xc7_grid.items():
        if t in clb_types:
            for dx in [-1, 1]:
                if xc7_grid.get((x + dx, y)) in int_types:
                    clb_adjacent_int_cols.add(x + dx)

    bridge_count = 0
    for y in range(Y):
        row_int = [
            (x, xc7_grid[(x, y)]) for x in range(X) if xc7_grid.get((x, y)) in int_types
        ]
        if not row_int:
            continue
        isolated = [(x, t) for x, t in row_int if x not in clb_adjacent_int_cols]
        connected = [(x, t) for x, t in row_int if x in clb_adjacent_int_cols]
        if not isolated or not connected:
            continue
        for iso_x, iso_type in isolated:
            best = None
            best_dist = 999
            for con_x, con_type in connected:
                if con_type == iso_type and abs(con_x - iso_x) < best_dist:
                    best_dist = abs(con_x - iso_x)
                    best = con_x
            if best is None:
                continue
            shared = wire_sets.get(iso_type, set())
            for w in shared:
                iso_key = (iso_x, y, w)
                con_key = (best, y, w)
                if iso_key in wire_parent and con_key in wire_parent:
                    uf_union(iso_key, con_key)
                    bridge_count += 1

    print(f"Bridged {bridge_count} wires across CMT gaps")

    groups = defaultdict(list)
    for key in wire_parent:
        root = uf_find(key)
        groups[root].append(key)

    wires_in_nodes = set()
    node_count = 0
    for members in groups.values():
        if len(members) < 2:
            continue
        ch.add_node([NodeWire(x, y, w) for x, y, w in members])
        for m in members:
            wires_in_nodes.add(m)
        node_count += 1

    print(f"Created {node_count} inter-tile routing nodes")
    print(
        f"prjxray PIPs: total={pip_stats['total']} "
        f"bidi_reversed={pip_stats['bidi']} "
        f"pseudo={pip_stats['pseudo']} "
        f"pass_tx={pip_stats['pass_tx']}"
    )
    classes = pip_stats.get("by_class")
    if classes:
        breakdown = ", ".join(
            f"{name}={count}" for name, count in sorted(classes.items())
        )
        print(f"prjxray PIP timing classes: {breakdown}")

    # Clock relay mesh: synthetic tileconn joins each tile's E/N boundary wire to its
    # neighbour's W/S wire, so a clock crosses the fabric as a chain of single PIPs.
    clock_relay_pairs_h = [
        [f"CLK_RELAY_{side}_{c}_E", f"CLK_RELAY_{side}_{c}_W"]
        for side in ("OUT", "IN")
        for c in range(CLOCK_RELAY_LANES)
    ]
    clock_relay_pairs_v = [
        [f"CLK_RELAY_{side}_{c}_S", f"CLK_RELAY_{side}_{c}_N"]
        for side in ("OUT", "IN")
        for c in range(CLOCK_RELAY_LANES)
    ]
    _relay_types = ("CLB", "BRAM", "DSP", "IOB_W", "IOB_E", "CLK_BUFG")
    for lhs in _relay_types:
        for rhs in _relay_types:
            tileconn.append(
                {
                    "tile_types": [lhs, rhs],
                    "grid_deltas": [1, 0],
                    "wire_pairs": list(clock_relay_pairs_h),
                }
            )
            tileconn.append(
                {
                    "tile_types": [lhs, rhs],
                    "grid_deltas": [0, 1],
                    "wire_pairs": list(clock_relay_pairs_v),
                }
            )
    direct_tileconn_types = direct_tileconn_types | {"CLK_BUFG", "IOB_W", "IOB_E"}

    # IOB<->composite tileconn from the real IO_INT_INTERFACE<->INT pairs, unifying
    # the interface wires with the composite's renamed INT_L/INT_R member wires.
    iface_to_int = {}
    for conn in tileconn:
        a, b = conn["tile_types"]
        dx, dy = conn.get("grid_deltas", [0, 0])
        if a in ("IO_INT_INTERFACE_L", "IO_INT_INTERFACE_R") and b in (
            "INT_L",
            "INT_R",
        ):
            iface_to_int[(a, b)] = (dx, dy, conn["wire_pairs"])
        elif b in ("IO_INT_INTERFACE_L", "IO_INT_INTERFACE_R") and a in (
            "INT_L",
            "INT_R",
        ):
            swapped = [[pb, pa] for pa, pb in conn["wire_pairs"]]
            iface_to_int[(b, a)] = (-dx, -dy, swapped)

    # A composite is one grid cell, so its IOB neighbour is one cell away whatever the member's dx.
    iob_composite_conns = []
    iob_composite_pair_count = 0
    for comp_type, info in composite_infos.items():
        spec = info.get("spec")
        rename = info.get("wire_rename")
        if spec is None or rename is None:
            continue
        for m_idx, member in enumerate(spec.members):
            if member.tile_type == "INT_L":
                iface_type = "IO_INT_INTERFACE_L"
                iob_type = "IOB_W"
                iob_delta = [1, 0]
            elif member.tile_type == "INT_R":
                iface_type = "IO_INT_INTERFACE_R"
                iob_type = "IOB_E"
                iob_delta = [-1, 0]
            else:
                continue
            key = (iface_type, member.tile_type)
            if key not in iface_to_int:
                continue
            _real_dx, _real_dy, real_pairs = iface_to_int[key]
            renamed_pairs = []
            for iface_wire, int_wire in real_pairs:
                renamed = rename.get((m_idx, int_wire))
                if renamed is None:
                    continue
                renamed_pairs.append([iface_wire, renamed])
            if not renamed_pairs:
                continue
            iob_composite_conns.append(
                {
                    "tile_types": [iob_type, comp_type],
                    "grid_deltas": iob_delta,
                    "wire_pairs": renamed_pairs,
                }
            )
            iob_composite_pair_count += len(renamed_pairs)
    tileconn.extend(iob_composite_conns)
    print(
        f"Added {len(iob_composite_conns)} IOB_{{W,E}}↔composite tileconn "
        f"entries ({iob_composite_pair_count} wire pairs) from real "
        f"IO_INT_INTERFACE_{{L,R}}↔INT_{{L,R}} pairs"
    )

    if direct_tileconn_types:
        print("Creating synthetic inter-tile routing components...")
        direct_parent = {}
        direct_rank = {}

        def direct_find(key):
            while direct_parent[key] != key:
                direct_parent[key] = direct_parent[direct_parent[key]]
                key = direct_parent[key]
            return key

        def direct_add(key):
            if key not in direct_parent:
                direct_parent[key] = key
                direct_rank[key] = 0

        def direct_union(a, b):
            direct_add(a)
            direct_add(b)
            ra, rb = direct_find(a), direct_find(b)
            if ra == rb:
                return False
            if direct_rank[ra] < direct_rank[rb]:
                ra, rb = rb, ra
            direct_parent[rb] = ra
            if direct_rank[ra] == direct_rank[rb]:
                direct_rank[ra] += 1
            return True

        direct_pair_count = 0
        direct_union_count = 0
        direct_overlap_count = 0

        # Tileconn pairs inside one composite were absorbed as PIPs, losing node
        # equivalence. Restore it for long wires (LH/LV) only: unifying short wires
        # too would add millions of tiny nodes and break routing-shape dedup.
        def _is_long_wire(name):
            if name.startswith("M") and "_" in name:
                name = name.split("_", 1)[1]
            for tap in ("CLBLL_", "CLBLM_", "INT_INTERFACE_", "BRAM_"):
                if name.startswith(tap):
                    name = name[len(tap) :]
                    break
            return name.startswith(("LH", "LV"))

        internal_pair_count = 0
        internal_union_count = 0
        for comp_type, info in composite_infos.items():
            spec = info.get("spec")
            rename = info.get("wire_rename")
            if spec is None or rename is None:
                continue
            member_idx_by_tiletype = defaultdict(list)
            for idx, m in enumerate(spec.members):
                member_idx_by_tiletype[m.tile_type].append((idx, m))
            comp_tiles = tiles_by_xc7_type.get(comp_type, [])
            for conn in tileconn:
                a_type = conn["tile_types"][0]
                b_type = conn["tile_types"][1]
                touches_direct_type = (
                    a_type in direct_tileconn_types or b_type in direct_tileconn_types
                )
                if touches_direct_type:
                    continue
                dx = conn.get("grid_deltas", [0, 0])[0]
                dy = conn.get("grid_deltas", [0, 0])[1]
                for a_idx, a_m in member_idx_by_tiletype.get(a_type, []):
                    for b_idx, b_m in member_idx_by_tiletype.get(b_type, []):
                        if (a_m.dx + dx, a_m.dy + dy) != (b_m.dx, b_m.dy):
                            continue
                        for wa, wb in conn["wire_pairs"]:
                            if not (_is_long_wire(wa) and _is_long_wire(wb)):
                                continue
                            if (a_idx, wa) not in rename or (b_idx, wb) not in rename:
                                continue
                            new_a = rename[(a_idx, wa)]
                            new_b = rename[(b_idx, wb)]
                            for tx, ty in comp_tiles:
                                if not (0 <= tx < X and 0 <= ty < Y):
                                    continue
                                a_key = (tx, ty, new_a)
                                b_key = (tx, ty, new_b)
                                if a_key in wires_in_nodes or b_key in wires_in_nodes:
                                    continue
                                internal_pair_count += 1
                                if direct_union(a_key, b_key):
                                    internal_union_count += 1
        print(
            f"Intra-composite long-wire unifications: "
            f"{internal_union_count} unions from {internal_pair_count} pairs"
        )

        for conn in tileconn:
            a_type = conn["tile_types"][0]
            b_type = conn["tile_types"][1]
            # The other side may be a composite, so IOB<->composite pairs fire here.
            touches_direct_type = (
                a_type in direct_tileconn_types or b_type in direct_tileconn_types
            )
            if not touches_direct_type:
                continue
            dx = conn.get("grid_deltas", [0, 0])[0]
            dy = conn.get("grid_deltas", [0, 0])[1]
            a_wires = tile_wire_sets.get(a_type, set())
            b_wires = tile_wire_sets.get(b_type, set())
            for ax, ay in tiles_by_xc7_type.get(a_type, []):
                bx, by = ax + dx, ay + dy
                if not (0 <= bx < X and 0 <= by < Y):
                    continue
                if xc7_grid.get((bx, by)) != b_type:
                    continue
                for aw, bw in conn["wire_pairs"]:
                    if aw not in a_wires or bw not in b_wires:
                        continue
                    a_key = (ax, ay, aw)
                    b_key = (bx, by, bw)
                    if a_key in wires_in_nodes or b_key in wires_in_nodes:
                        direct_overlap_count += 1
                        continue
                    direct_pair_count += 1
                    if direct_union(a_key, b_key):
                        direct_union_count += 1

        direct_groups = defaultdict(list)
        for key in direct_parent:
            direct_groups[direct_find(key)].append(key)

        direct_node_count = 0
        direct_wire_count = 0
        for members in direct_groups.values():
            if len(members) < 2:
                continue
            # Sort so same-shape nodes at different positions share a NodeShape key
            # regardless of union order.
            members_sorted = sorted(members, key=lambda m: (m[1], m[0], m[2]))
            ch.add_node([NodeWire(x, y, w) for x, y, w in members_sorted])
            for m in members_sorted:
                wires_in_nodes.add(m)
            direct_wire_count += len(members_sorted)
            direct_node_count += 1
        print(
            "Created "
            f"{direct_node_count} synthetic inter-tile routing nodes "
            f"from {direct_pair_count} tileconn pairs "
            f"({direct_wire_count} wires, {direct_union_count} unions, "
            f"{direct_overlap_count} pre-owned pairs skipped)"
        )

    speed = SPEED_GRADE
    tmg = ch.set_speed_grades([speed])
    # Span delay is 10 per tile, keeping the A* heuristic (10 per Manhattan tile)
    # admissible; DELIVER and MUX cost more to keep A* out of deep switch matrices.
    span_classes = [(f"SPAN{n}", 10 * n) for n in (1, 2, 4, 6, 12, 18)]
    # Keep bare SPAN registered for any caller that still emits it.
    span_classes.append(("SPAN", 10))
    for name, delay in [
        *span_classes,
        ("DELIVER", 50),
        ("MUX", 150),
        ("SWINPUT", 50),
        ("TILE_ROUTING", 10),
        # PSEUDO: route-through PIPs, cheap so BEL-pin delivery through them is not penalised.
        ("PSEUDO", 30),
        # PASS: hard-IP-internal pass transistors, priced above MUX.
        ("PASS", 200),
    ]:
        tmg.set_pip_class(
            grade=speed,
            name=name,
            delay=TimingValue(delay),
            in_cap=TimingValue(5000),
            out_res=TimingValue(1000),
        )

    sdf_arcs = cell_timing(
        timings_dir=Path(xray) / "timings",
        bel_pins=_bel_pins(ch, bel_types=bel_types_created & BEL_ARCS.keys()),
    )
    for bel_type in sorted(bel_types_created):
        variant = ch.timing.add_cell_variant(speed, bel_type)
        if bel_type in sdf_arcs:
            for arc in sdf_arcs[bel_type]:
                _add_cell_arc(variant, arc)
        elif bel_type in NOTIONAL_BUFFERS:
            variant.add_comb_arc("I", "O", TimingValue(100))

    ch.strs.known_id_count = 0
    ch.write_bba(output_bba)
    print(f"Wrote {output_bba}")


def get_or_create_xc7_hybrid(output_bin, xray, tilegrid, tileconn, size=None):
    """Return path to a cached .bin, regenerating only if inputs changed."""
    content_hash = _input_hash(__file__, xray, tilegrid, tileconn, size)

    if _is_cached(output_bin, content_hash):
        size_mb = os.path.getsize(output_bin) / (1024 * 1024)
        print(f"Using cached XC7 hybrid chipdb: {output_bin} ({size_mb:.1f} MB)")
        return output_bin

    print("Generating XC7 hybrid chipdb (this is cached for future runs)...")
    t0 = time.time()

    bba_path = output_bin.replace(".bin", ".bba")
    generate_xc7_hybrid(bba_path, xray, tilegrid, tileconn, size)

    print("Assembling binary...")
    subprocess.run([BBASM, "--le", bba_path, output_bin], check=True)

    os.remove(bba_path)
    _save_hash(output_bin, content_hash)

    size_mb = os.path.getsize(output_bin) / (1024 * 1024)
    elapsed = time.time() - t0
    print(f"XC7 hybrid chipdb: {size_mb:.1f} MB ({elapsed:.1f}s)")
    return output_bin


def main():
    parser = argparse.ArgumentParser(
        description="Generate hybrid chipdb: real XC7 tiles + synthetic LUT6/DFF BELs"
    )
    parser.add_argument(
        "output",
        nargs="?",
        default=path.join(CHIPDB_DIR, "xc7_hybrid.bin"),
        help="Output .bin file path (default: chip_database/xc7_hybrid.bin)",
    )
    parser.add_argument("--xray", required=True, help="Path to prjxray-db/artix7")
    parser.add_argument("--tilegrid", required=True, help="Path to tilegrid.json")
    parser.add_argument("--tileconn", required=True, help="Path to tileconn.json")
    parser.add_argument(
        "--size",
        default=None,
        help="Override grid size NxN (default: use tilegrid dimensions)",
    )
    parser.add_argument(
        "--force", action="store_true", help="Force regeneration even if cached"
    )
    args = parser.parse_args()

    output_bin = args.output
    if output_bin.endswith(".bba"):
        output_bin = output_bin.replace(".bba", ".bin")

    if args.force:
        for f in (output_bin, output_bin + ".hash"):
            if path.exists(f):
                os.remove(f)

    get_or_create_xc7_hybrid(
        output_bin, args.xray, args.tilegrid, args.tileconn, args.size
    )


if __name__ == "__main__":
    main()
