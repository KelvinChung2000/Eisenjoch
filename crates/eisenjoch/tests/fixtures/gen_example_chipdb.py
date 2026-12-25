"""Generate a small example arch chipdb, 10x10 with the edge IOBs, for the tests.

Adapted from upstream nextpnr himbaechel/uarch/example/example_arch_gen.py.
`himbaechel_dbgen` comes from `$EISENJOCH_UPSTREAM`, else the third_party/nextpnr submodule.
"""

import os
import sys
from dataclasses import dataclass
from itertools import product
from pathlib import Path
from typing import TYPE_CHECKING

HERE = Path(__file__).resolve().parent
SUBMODULE = HERE.parents[3] / "third_party/nextpnr"
CPP_NEXTPNR = Path(os.environ.get("EISENJOCH_UPSTREAM") or SUBMODULE)
sys.path.append(str(CPP_NEXTPNR / "himbaechel"))
from himbaechel_dbgen.chip import (  # noqa: E402
    BBAStruct,
    BelData,
    Chip,
    ClockEdge,
    IdString,
    NodeWire,
    PinType,
    PipData,
    TileType,
    TimingValue,
)

if TYPE_CHECKING:
    from himbaechel_dbgen.bba import BBAWriter


@dataclass
class FasmFeature(BBAStruct):
    feature: IdString

    def serialise(self, context: str, bba: BBAWriter) -> None:  # noqa: ARG002
        bba.u32(self.feature.index)


def create_pip(tt: TileType, src: str, dst: str, timing_class: str = "") -> PipData:
    pip = tt.create_pip(src, dst, timing_class=timing_class)
    pip.extra_data = FasmFeature(tt.strs.id(f"{dst}.{src}"))
    return pip


def create_bel(tt: TileType, name: str, bel_type: str, z: int) -> BelData:
    bel = tt.create_bel(name, bel_type, z=z)
    bel.extra_data = FasmFeature(bel.name)
    return bel


X = 10
Y = 10
LUT_INPUTS = 6
SLICES_PER_TILE = 8
LOCAL_WIRES_PER_TILE = SLICES_PER_TILE * (LUT_INPUTS + 1) + 16
INPUT_PIP_STRIDE = 6
OUTPUT_PIP_STRIDE = 6

NEIGHBOUR_OFFSETS = {
    "N": (0, -1),
    "NE": (1, -1),
    "E": (1, 0),
    "SE": (1, 1),
    "S": (0, 1),
    "SW": (-1, 1),
    "W": (-1, 0),
    "NW": (-1, -1),
}


def create_switch_matrix(tt: TileType, inputs: list[str], outputs: list[str]) -> None:
    tt.create_wire("GND", "GND", const_value="GND")
    tt.create_wire("VCC", "VCC", const_value="VCC")
    for i in range(LOCAL_WIRES_PER_TILE):
        tt.create_wire(f"SWITCH{i}", "SWITCH")
    for i, d in product(range(LOCAL_WIRES_PER_TILE), NEIGHBOUR_OFFSETS):
        tt.create_wire(f"{d}{i}", f"NEIGH_{d}")
    for i, w in enumerate(inputs):
        for j in range((i % INPUT_PIP_STRIDE), LOCAL_WIRES_PER_TILE, INPUT_PIP_STRIDE):
            create_pip(tt, f"SWITCH{j}", w, timing_class="SWINPUT")
    for i, w in enumerate(outputs):
        for j in range(
            (i % OUTPUT_PIP_STRIDE), LOCAL_WIRES_PER_TILE, OUTPUT_PIP_STRIDE
        ):
            create_pip(tt, w, f"SWITCH{j}", timing_class="SWINPUT")
    for i in range(LOCAL_WIRES_PER_TILE):
        create_pip(tt, "GND", f"SWITCH{i}")
        create_pip(tt, "VCC", f"SWITCH{i}")
    for i in range(LOCAL_WIRES_PER_TILE):
        for j, d in enumerate(NEIGHBOUR_OFFSETS):
            create_pip(
                tt,
                f"{d}{(i + j) % LOCAL_WIRES_PER_TILE}",
                f"SWITCH{i}",
                timing_class="SWNEIGH",
            )
    tt.create_wire("CLK_PREV", "CLK_ROUTE")
    create_pip(tt, "CLK_PREV", "CLK")

    tt.create_group("SWITCHBOX", "SWITCHBOX")


def create_logic_tiletype(chip: Chip) -> None:
    tt = chip.create_tile_type("LOGIC")
    inputs = []
    outputs = []
    for i in range(SLICES_PER_TILE):
        for j in range(LUT_INPUTS):
            inputs.append(f"L{i}_I{j}")
            tt.create_wire(f"L{i}_I{j}", "LUT_INPUT")
        tt.create_wire(f"L{i}_D", "FF_DATA")
        tt.create_wire(f"L{i}_O", "LUT_OUT")
        tt.create_wire(f"L{i}_Q", "FF_OUT")
        outputs += [f"L{i}_O", f"L{i}_Q"]
    tt.create_wire("CLK", "TILE_CLK")
    for i in range(SLICES_PER_TILE):
        lut = create_bel(tt, f"L{i}_LUT", "LUT6", z=(i * 2 + 0))
        for j in range(LUT_INPUTS):
            tt.add_bel_pin(lut, f"I[{j}]", f"L{i}_I{j}", PinType.INPUT)
        tt.add_bel_pin(lut, "F", f"L{i}_O", PinType.OUTPUT)
        create_pip(tt, f"L{i}_O", f"L{i}_D")
        create_pip(tt, f"L{i}_I{LUT_INPUTS - 1}", f"L{i}_D")
        ff = create_bel(tt, f"L{i}_FF", "DFF", z=(i * 2 + 1))
        tt.add_bel_pin(ff, "D", f"L{i}_D", PinType.INPUT)
        tt.add_bel_pin(ff, "CLK", "CLK", PinType.INPUT)
        tt.add_bel_pin(ff, "Q", f"L{i}_Q", PinType.OUTPUT)
    create_switch_matrix(tt, inputs, outputs)


N_io = 2


def create_io_tiletype(chip: Chip) -> None:
    """Every IO tile has `GCLK_OUT`, but only the top-left one drives the clock with it."""
    tt = chip.create_tile_type("IO")
    inputs = []
    outputs = []
    for i in range(N_io):
        tt.create_wire(f"IO{i}_T", "IO_T")
        tt.create_wire(f"IO{i}_I", "IO_I")
        tt.create_wire(f"IO{i}_O", "IO_O")
        tt.create_wire(f"IO{i}_PAD", "IO_PAD")
        inputs += [f"IO{i}_T", f"IO{i}_I"]
        outputs += [f"IO{i}_O"]
    tt.create_wire("CLK", "TILE_CLK")
    for i in range(N_io):
        io = create_bel(tt, f"IO{i}", "IOB", z=i)
        tt.add_bel_pin(io, "I", f"IO{i}_I", PinType.INPUT)
        tt.add_bel_pin(io, "T", f"IO{i}_T", PinType.INPUT)
        tt.add_bel_pin(io, "O", f"IO{i}_O", PinType.OUTPUT)
        tt.add_bel_pin(io, "PAD", f"IO{i}_PAD", PinType.INOUT)
    tt.create_wire("GCLK_OUT", "GCLK")
    create_pip(tt, "IO0_O", "GCLK_OUT")
    create_switch_matrix(tt, inputs, outputs)


def create_bram_tiletype(chip: Chip) -> None:
    addr_bits = 9
    data_bits = 16

    tt = chip.create_tile_type("BRAM")
    inputs = [f"RAM_WA{i}" for i in range(addr_bits)]
    inputs += [f"RAM_RA{i}" for i in range(addr_bits)]
    inputs += [f"RAM_WE{i}" for i in range(data_bits // 8)]
    inputs += [f"RAM_DI{i}" for i in range(data_bits)]
    outputs = [f"RAM_DO{i}" for i in range(data_bits)]
    for w in inputs:
        tt.create_wire(w, "RAM_IN")
    for w in outputs:
        tt.create_wire(w, "RAM_OUT")
    tt.create_wire("CLK", "TILE_CLK")
    ram = create_bel(tt, "RAM", f"BRAM_{2**addr_bits}X{data_bits}", z=0)
    tt.add_bel_pin(ram, "CLK", "CLK", PinType.INPUT)
    for i in range(addr_bits):
        tt.add_bel_pin(ram, f"WA[{i}]", f"RAM_WA{i}", PinType.INPUT)
        tt.add_bel_pin(ram, f"RA[{i}]", f"RAM_RA{i}", PinType.INPUT)
    for i in range(data_bits // 8):
        tt.add_bel_pin(ram, f"WE[{i}]", f"RAM_WE{i}", PinType.INPUT)
    for i in range(data_bits):
        tt.add_bel_pin(ram, f"DI[{i}]", f"RAM_DI{i}", PinType.INPUT)
        tt.add_bel_pin(ram, f"DO[{i}]", f"RAM_DO{i}", PinType.OUTPUT)
    create_switch_matrix(tt, inputs, outputs)


def create_corner_tiletype(ch: Chip) -> None:
    tt = ch.create_tile_type("NULL")
    tt.create_wire("CLK", "TILE_CLK")
    tt.create_wire("CLK_PREV", "CLK_ROUTE")
    create_pip(tt, "CLK_PREV", "CLK")

    tt.create_wire("GND", "GND", const_value="GND")
    tt.create_wire("VCC", "VCC", const_value="VCC")

    gnd = create_bel(tt, "GND_DRV", "GND_DRV", z=0)
    tt.add_bel_pin(gnd, "GND", "GND", PinType.OUTPUT)
    vcc = create_bel(tt, "VCC_DRV", "VCC_DRV", z=1)
    tt.add_bel_pin(vcc, "VCC", "VCC", PinType.OUTPUT)


def tile_type_at(x: int, y: int) -> str:
    on_edge = (x in (0, X - 1), y in (0, Y - 1))
    if all(on_edge):
        return "NULL"
    if any(on_edge):
        return "IO"
    return "BRAM" if y % 15 == 7 else "LOGIC"


def switch_nodes(x: int, y: int) -> list[list[NodeWire]]:
    nodes = [[NodeWire(x, y, f"SWITCH{i}")] for i in range(LOCAL_WIRES_PER_TILE)]
    for d, (dx, dy) in NEIGHBOUR_OFFSETS.items():
        x1, y1 = x - dx, y - dy
        if x1 not in range(X) or y1 not in range(Y) or tile_type_at(x1, y1) == "NULL":
            continue
        for i, node in enumerate(nodes):
            node.append(NodeWire(x1, y1, f"{d}{i}"))
    return nodes


def clock_node(x: int, y: int) -> list[NodeWire]:
    """Join the clock of a tile to the tile before it, along row 0 and then down."""
    if y != 0:
        return [NodeWire(x, y - 1, "CLK"), NodeWire(x, y, "CLK_PREV")]
    source = NodeWire(1, 0, "GCLK_OUT") if x == 0 else NodeWire(x - 1, y, "CLK")
    return [source, NodeWire(x, y, "CLK_PREV"), NodeWire(x, y + 1, "CLK_PREV")]


def create_nodes(ch: Chip) -> None:
    for y in range(Y):
        for x in range(X):
            if tile_type_at(x, y) != "NULL":
                for node in switch_nodes(x, y):
                    ch.add_node(node)
            if y != 1:
                ch.add_node(clock_node(x, y))


def set_timings(ch: Chip) -> None:
    speed = "DEFAULT"
    tmg = ch.set_speed_grades([speed])
    tmg.set_pip_class(
        grade=speed,
        name="SWINPUT",
        delay=TimingValue(80),
        in_cap=TimingValue(5000),
        out_res=TimingValue(1000),
    )
    tmg.set_pip_class(
        grade=speed,
        name="SWOUTPUT",
        delay=TimingValue(100),
        in_cap=TimingValue(5000),
        out_res=TimingValue(800),
    )
    tmg.set_pip_class(
        grade=speed,
        name="SWNEIGH",
        delay=TimingValue(120),
        in_cap=TimingValue(7000),
        out_res=TimingValue(1200),
    )
    lut = ch.timing.add_cell_variant(speed, "LUT6")
    for j in range(LUT_INPUTS):
        late = 150 + j * 15
        lut.add_comb_arc(
            f"I[{j}]",
            "F",
            TimingValue(
                fast_min=100 + j * 10, fast_max=late, slow_min=late, slow_max=late
            ),
        )
    dff = ch.timing.add_cell_variant(speed, "DFF")
    dff.add_setup_hold("CLK", "D", ClockEdge.RISING, TimingValue(150), TimingValue(25))
    dff.add_clock_out(
        "CLK",
        "Q",
        ClockEdge.RISING,
        TimingValue(fast_min=120, fast_max=200, slow_min=200, slow_max=200),
    )


def main() -> None:
    """Write the chipdb to `argv[1]`.

    The Rust loader reads every constid from the chipdb, unlike C++ nextpnr with its
    compiled-in IDs, so the known id count is zero.
    """
    ch = Chip("example", "EX1", X, Y)
    ch.strs.read_constids(HERE / "constids.inc")
    ch.read_gfxids(HERE / "gfxids.inc")
    create_logic_tiletype(ch)
    create_io_tiletype(ch)
    create_bram_tiletype(ch)
    create_corner_tiletype(ch)
    for x in range(X):
        for y in range(Y):
            ch.set_tile_type(x, y, tile_type_at(x, y))
    create_nodes(ch)
    set_timings(ch)
    ch.strs.known_id_count = 0
    ch.write_bba(sys.argv[1])


if __name__ == "__main__":
    main()
