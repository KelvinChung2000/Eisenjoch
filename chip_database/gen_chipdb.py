"""Generate a parameterized example arch chipdb for benchmarking.

Usage: python gen_chipdb.py <output.bba> [--size NxN]   (default 100x100, ~71000 LUT6s)

Each LOGIC tile has 8 slices of LUT6 + DFF + DLATCH with a per-FF CLK0/CLK1 mux;
BRAM tiles sit on every 15th row, IO tiles on the edges.
"""

import argparse
import os
import sys
from os import path

# himbaechel_dbgen: $EISENJOCH_UPSTREAM, else the third_party/nextpnr submodule.
CPP_NEXTPNR = os.environ.get("EISENJOCH_UPSTREAM") or path.join(
    path.dirname(path.dirname(path.abspath(__file__))), "third_party", "nextpnr"
)
sys.path.append(path.join(CPP_NEXTPNR, "himbaechel"))
from himbaechel_dbgen.bba import BBAWriter
from himbaechel_dbgen.chip import *


@dataclass
class FasmFeature(BBAStruct):
    feature: IdString

    def serialise(self, context: str, bba: BBAWriter):
        bba.u32(self.feature.index)


def create_pip(tt: TileType, src: str, dst: str, timing_class: str = "") -> PipData:
    pip = tt.create_pip(src, dst, timing_class=timing_class)
    pip.extra_data = FasmFeature(tt.strs.id(f"{dst}.{src}"))
    return pip


def create_bel(tt: TileType, name: str, type: str, z: int) -> BelData:
    bel = tt.create_bel(name, type, z=z)
    bel.extra_data = FasmFeature(bel.name)
    return bel


LUT_INPUTS = 6
SLICES_PER_TILE = 8
N_IO = 2
N_CLK = 2
LOCAL_WIRES_PER_TILE = SLICES_PER_TILE * (LUT_INPUTS + 1) + 16
INPUT_PIP_STRIDE = 6
OUTPUT_PIP_STRIDE = 6

dirs = [  # name, dx, dy
    ("N", 0, -1),
    ("NE", 1, -1),
    ("E", 1, 0),
    ("SE", 1, 1),
    ("S", 0, 1),
    ("SW", -1, 1),
    ("W", -1, 0),
    ("NW", -1, -1),
]

FIXTURES_DIR = path.join(
    path.dirname(path.abspath(__file__)),
    "..",
    "crates",
    "eisenjoch",
    "tests",
    "fixtures",
)


def create_switch_matrix(tt, inputs, outputs):
    tt.create_wire("GND", "GND", const_value="GND")
    tt.create_wire("VCC", "VCC", const_value="VCC")
    for i in range(LOCAL_WIRES_PER_TILE):
        tt.create_wire(f"SWITCH{i}", "SWITCH")
    for i in range(LOCAL_WIRES_PER_TILE):
        for d, dx, dy in dirs:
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
        for j, (d, dx, dy) in enumerate(dirs):
            create_pip(
                tt,
                f"{d}{(i + j) % LOCAL_WIRES_PER_TILE}",
                f"SWITCH{i}",
                timing_class="SWNEIGH",
            )
            create_pip(
                tt,
                f"SWITCH{i}",
                f"{d}{(i + j) % LOCAL_WIRES_PER_TILE}",
                timing_class="SWNEIGH",
            )
    for c in range(N_CLK):
        if not tt.has_wire(f"CLK{c}"):
            tt.create_wire(f"CLK{c}", "TILE_CLK")
        tt.create_wire(f"CLK{c}_PREV", "CLK_ROUTE")
        create_pip(tt, f"CLK{c}_PREV", f"CLK{c}")
        for j in range(0, LOCAL_WIRES_PER_TILE, INPUT_PIP_STRIDE):
            create_pip(tt, f"SWITCH{j}", f"CLK{c}")
        create_pip(tt, f"CLK{c}", f"SWITCH{c}")
    tt.create_group("SWITCHBOX", "SWITCHBOX")


def create_logic_tiletype(chip):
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
        tt.create_wire(f"L{i}_CLK", "FF_CLK")
        outputs += [f"L{i}_O", f"L{i}_Q"]

    # Clock wires must exist before the switch matrix adds PIPs to them.
    for c in range(N_CLK):
        tt.create_wire(f"CLK{c}", "TILE_CLK")

    for i in range(SLICES_PER_TILE):
        for c in range(N_CLK):
            create_pip(tt, f"CLK{c}", f"L{i}_CLK")

        lut = create_bel(tt, f"L{i}_LUT", "LUT6", z=(i * 3 + 0))
        for j in range(LUT_INPUTS):
            tt.add_bel_pin(lut, f"I[{j}]", f"L{i}_I{j}", PinType.INPUT)
        tt.add_bel_pin(lut, "F", f"L{i}_O", PinType.OUTPUT)

        create_pip(tt, f"L{i}_O", f"L{i}_D")
        create_pip(tt, f"L{i}_I{LUT_INPUTS - 1}", f"L{i}_D")

        ff = create_bel(tt, f"L{i}_FF", "DFF", z=(i * 3 + 1))
        tt.add_bel_pin(ff, "D", f"L{i}_D", PinType.INPUT)
        tt.add_bel_pin(ff, "CLK", f"L{i}_CLK", PinType.INPUT)
        tt.add_bel_pin(ff, "Q", f"L{i}_Q", PinType.OUTPUT)

        # DLATCH shares D and Q wires with the DFF.
        latch = create_bel(tt, f"L{i}_LATCH", "DLATCH", z=(i * 3 + 2))
        tt.add_bel_pin(latch, "D", f"L{i}_D", PinType.INPUT)
        tt.add_bel_pin(latch, "G", f"L{i}_CLK", PinType.INPUT)
        tt.add_bel_pin(latch, "Q", f"L{i}_Q", PinType.OUTPUT)

    create_switch_matrix(tt, inputs, outputs)

    # GND/VCC drive clock/gate pins so latches can be always transparent.
    for i in range(SLICES_PER_TILE):
        create_pip(tt, "GND", f"L{i}_CLK")
        create_pip(tt, "VCC", f"L{i}_CLK")

    return tt


def create_io_tiletype(chip):
    tt = chip.create_tile_type("IO")
    inputs = []
    outputs = []
    for i in range(N_IO):
        tt.create_wire(f"IO{i}_T", "IO_T")
        tt.create_wire(f"IO{i}_I", "IO_I")
        tt.create_wire(f"IO{i}_O", "IO_O")
        tt.create_wire(f"IO{i}_PAD", "IO_PAD")
        inputs += [f"IO{i}_T", f"IO{i}_I"]
        outputs += [f"IO{i}_O"]
    for c in range(N_CLK):
        tt.create_wire(f"CLK{c}", "TILE_CLK")
    for i in range(N_IO):
        io = create_bel(tt, f"IO{i}", "IOB", z=i)
        tt.add_bel_pin(io, "I", f"IO{i}_I", PinType.INPUT)
        tt.add_bel_pin(io, "T", f"IO{i}_T", PinType.INPUT)
        tt.add_bel_pin(io, "O", f"IO{i}_O", PinType.OUTPUT)
        tt.add_bel_pin(io, "PAD", f"IO{i}_PAD", PinType.INOUT)
    # IO0 drives GCLK0, IO1 drives GCLK1.
    for c in range(N_CLK):
        tt.create_wire(f"GCLK{c}_OUT", "GCLK")
        create_pip(tt, f"IO{c}_O", f"GCLK{c}_OUT")
    create_switch_matrix(tt, inputs, outputs)
    return tt


def create_bram_tiletype(chip):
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
    for c in range(N_CLK):
        tt.create_wire(f"CLK{c}", "TILE_CLK")
    tt.create_wire("RAM_CLK", "FF_CLK")
    for c in range(N_CLK):
        create_pip(tt, f"CLK{c}", "RAM_CLK")
    ram = create_bel(tt, "RAM", f"BRAM_{2**addr_bits}X{data_bits}", z=0)
    tt.add_bel_pin(ram, "CLK", "RAM_CLK", PinType.INPUT)
    for i in range(addr_bits):
        tt.add_bel_pin(ram, f"WA[{i}]", f"RAM_WA{i}", PinType.INPUT)
        tt.add_bel_pin(ram, f"RA[{i}]", f"RAM_RA{i}", PinType.INPUT)
    for i in range(data_bits // 8):
        tt.add_bel_pin(ram, f"WE[{i}]", f"RAM_WE{i}", PinType.INPUT)
    for i in range(data_bits):
        tt.add_bel_pin(ram, f"DI[{i}]", f"RAM_DI{i}", PinType.INPUT)
        tt.add_bel_pin(ram, f"DO[{i}]", f"RAM_DO{i}", PinType.OUTPUT)
    create_switch_matrix(tt, inputs, outputs)
    return tt


def create_corner_tiletype(chip):
    tt = chip.create_tile_type("NULL")
    for c in range(N_CLK):
        tt.create_wire(f"CLK{c}", "TILE_CLK")
        tt.create_wire(f"CLK{c}_PREV", "CLK_ROUTE")
        create_pip(tt, f"CLK{c}_PREV", f"CLK{c}")
    tt.create_wire("GND", "GND", const_value="GND")
    tt.create_wire("VCC", "VCC", const_value="VCC")
    gnd = create_bel(tt, "GND_DRV", "GND_DRV", z=0)
    tt.add_bel_pin(gnd, "GND", "GND", PinType.OUTPUT)
    vcc = create_bel(tt, "VCC_DRV", "VCC_DRV", z=1)
    tt.add_bel_pin(vcc, "VCC", "VCC", PinType.OUTPUT)
    return tt


def is_corner(x, y, X, Y):
    return ((x == 0) or (x == (X - 1))) and ((y == 0) or (y == (Y - 1)))


def create_nodes(ch, X, Y):
    for y in range(Y):
        for x in range(X):
            if not is_corner(x, y, X, Y):
                local_nodes = [
                    [NodeWire(x, y, f"SWITCH{i}")] for i in range(LOCAL_WIRES_PER_TILE)
                ]
                for d, dx, dy in dirs:
                    x1 = x - dx
                    y1 = y - dy
                    if (
                        x1 < 0
                        or x1 >= X
                        or y1 < 0
                        or y1 >= Y
                        or is_corner(x1, y1, X, Y)
                    ):
                        continue
                    for i in range(LOCAL_WIRES_PER_TILE):
                        local_nodes[i].append(NodeWire(x1, y1, f"{d}{i}"))
                for n in local_nodes:
                    ch.add_node(n)

            for c in range(N_CLK):
                gclk_tile_x = c + 1
                if y != 1:
                    if y == 0:
                        if x == 0:
                            clk_node = [NodeWire(gclk_tile_x, 0, f"GCLK{c}_OUT")]
                        else:
                            clk_node = [NodeWire(x - 1, y, f"CLK{c}")]
                    else:
                        clk_node = [NodeWire(x, y - 1, f"CLK{c}")]
                    clk_node.append(NodeWire(x, y, f"CLK{c}_PREV"))
                    if y == 0:
                        clk_node.append(NodeWire(x, y + 1, f"CLK{c}_PREV"))
                    ch.add_node(clk_node)


def set_timings(ch):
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
        lut.add_comb_arc(f"I[{j}]", "F", TimingValue(150 + j * 15))
    dff = ch.timing.add_cell_variant(speed, "DFF")
    dff.add_setup_hold("CLK", "D", ClockEdge.RISING, TimingValue(150), TimingValue(25))
    dff.add_clock_out("CLK", "Q", ClockEdge.RISING, TimingValue(200))
    # DLATCH is modeled with combinational arcs.
    dlatch = ch.timing.add_cell_variant(speed, "DLATCH")
    dlatch.add_comb_arc("D", "Q", TimingValue(180))
    dlatch.add_comb_arc("G", "Q", TimingValue(200))


def main():
    parser = argparse.ArgumentParser(description="Generate benchmark chipdb")
    parser.add_argument("output", help="Output .bba file path")
    parser.add_argument(
        "--size", default="100x100", help="Grid size NxN (default: 100x100)"
    )
    args = parser.parse_args()

    parts = args.size.lower().split("x")
    X = int(parts[0])
    Y = int(parts[1]) if len(parts) > 1 else X

    logic_tiles = sum(
        1
        for x in range(X)
        for y in range(Y)
        if not is_corner(x, y, X, Y)
        and not (x == 0 or x == X - 1 or y == 0 or y == Y - 1)
        and y % 15 != 7
    )
    print(
        f"Grid: {X}x{Y}, ~{logic_tiles * SLICES_PER_TILE} LUT6s, ~{logic_tiles * SLICES_PER_TILE} DFFs/DLATCHes"
    )

    ch = Chip("example", "EX1", X, Y)
    ch.strs.read_constids(path.join(FIXTURES_DIR, "constids.inc"))
    ch.read_gfxids(path.join(FIXTURES_DIR, "gfxids.inc"))
    create_logic_tiletype(ch)
    create_io_tiletype(ch)
    create_bram_tiletype(ch)
    create_corner_tiletype(ch)

    for x in range(X):
        for y in range(Y):
            if x == 0 or x == X - 1:
                if y == 0 or y == Y - 1:
                    ch.set_tile_type(x, y, "NULL")
                else:
                    ch.set_tile_type(x, y, "IO")
            elif y == 0 or y == Y - 1:
                ch.set_tile_type(x, y, "IO")
            elif (y % 15) == 7:
                ch.set_tile_type(x, y, "BRAM")
            else:
                ch.set_tile_type(x, y, "LOGIC")

    create_nodes(ch, X, Y)
    set_timings(ch)
    ch.strs.known_id_count = 0
    ch.write_bba(args.output)


if __name__ == "__main__":
    main()
