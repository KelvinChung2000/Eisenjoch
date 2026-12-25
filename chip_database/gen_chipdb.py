"""Generate a parameterised example arch chipdb for benchmarking.

Each LOGIC tile has 8 slices of LUT6, DFF and DLATCH with a per-FF CLK0/CLK1 mux.
BRAM tiles sit on every 15th row, IO tiles on the edges.
"""

import argparse

from himbaechel_dbgen.chip import Chip, ClockEdge, NodeWire, PinType, TimingValue

from chip_database.neighbour_fabric import (
    DIRECTIONS,
    N_CLK,
    SPEED_GRADE,
    create_block_clock,
    create_clock_ladder,
    create_clock_wires,
    create_global_clock_drivers,
    create_io_bel,
    create_io_wires,
    create_switch_matrix,
    create_wires,
    open_chip,
    set_switch_timing,
    write_chip,
)

LUT_INPUTS = 6
SLICES_PER_TILE = 8
N_IO = 2
SWITCH_WIRES = SLICES_PER_TILE * (LUT_INPUTS + 1) + 16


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
        tt.create_wire(f"L{i}_CLK", "FF_CLK")
        outputs += [f"L{i}_O", f"L{i}_Q"]

    create_clock_wires(tt)

    for i in range(SLICES_PER_TILE):
        for c in range(N_CLK):
            tt.create_pip(f"CLK{c}", f"L{i}_CLK")

        lut = tt.create_bel(f"L{i}_LUT", "LUT6", z=(i * 3 + 0))
        for j in range(LUT_INPUTS):
            tt.add_bel_pin(lut, f"I[{j}]", f"L{i}_I{j}", PinType.INPUT)
        tt.add_bel_pin(lut, "F", f"L{i}_O", PinType.OUTPUT)

        tt.create_pip(f"L{i}_O", f"L{i}_D")
        tt.create_pip(f"L{i}_I{LUT_INPUTS - 1}", f"L{i}_D")

        ff = tt.create_bel(f"L{i}_FF", "DFF", z=(i * 3 + 1))
        tt.add_bel_pin(ff, "D", f"L{i}_D", PinType.INPUT)
        tt.add_bel_pin(ff, "CLK", f"L{i}_CLK", PinType.INPUT)
        tt.add_bel_pin(ff, "Q", f"L{i}_Q", PinType.OUTPUT)

        latch = tt.create_bel(f"L{i}_LATCH", "DLATCH", z=(i * 3 + 2))
        tt.add_bel_pin(latch, "D", f"L{i}_D", PinType.INPUT)
        tt.add_bel_pin(latch, "G", f"L{i}_CLK", PinType.INPUT)
        tt.add_bel_pin(latch, "Q", f"L{i}_Q", PinType.OUTPUT)

    create_switch_matrix(tt, inputs=inputs, outputs=outputs, size=SWITCH_WIRES)

    for i in range(SLICES_PER_TILE):
        tt.create_pip("GND", f"L{i}_CLK")
        tt.create_pip("VCC", f"L{i}_CLK")


def create_io_tiletype(chip: Chip) -> None:
    tt = chip.create_tile_type("IO")
    inputs = []
    outputs = []
    for i in range(N_IO):
        create_io_wires(tt, f"IO{i}")
        inputs += [f"IO{i}_T", f"IO{i}_I"]
        outputs.append(f"IO{i}_O")
    create_clock_wires(tt)
    for i in range(N_IO):
        create_io_bel(tt, f"IO{i}", z=i)
    create_global_clock_drivers(tt)
    create_switch_matrix(tt, inputs=inputs, outputs=outputs, size=SWITCH_WIRES)


def create_bram_tiletype(chip: Chip) -> None:
    addr_bits = 9
    data_bits = 16
    tt = chip.create_tile_type("BRAM")
    inputs = [f"RAM_WA{i}" for i in range(addr_bits)]
    inputs += [f"RAM_RA{i}" for i in range(addr_bits)]
    inputs += [f"RAM_WE{i}" for i in range(data_bits // 8)]
    inputs += [f"RAM_DI{i}" for i in range(data_bits)]
    outputs = [f"RAM_DO{i}" for i in range(data_bits)]
    create_wires(tt, inputs, "RAM_IN")
    create_wires(tt, outputs, "RAM_OUT")
    create_block_clock(tt, "RAM_CLK")
    ram = tt.create_bel("RAM", f"BRAM_{2**addr_bits}X{data_bits}", z=0)
    tt.add_bel_pin(ram, "CLK", "RAM_CLK", PinType.INPUT)
    for i in range(addr_bits):
        tt.add_bel_pin(ram, f"WA[{i}]", f"RAM_WA{i}", PinType.INPUT)
        tt.add_bel_pin(ram, f"RA[{i}]", f"RAM_RA{i}", PinType.INPUT)
    for i in range(data_bits // 8):
        tt.add_bel_pin(ram, f"WE[{i}]", f"RAM_WE{i}", PinType.INPUT)
    for i in range(data_bits):
        tt.add_bel_pin(ram, f"DI[{i}]", f"RAM_DI{i}", PinType.INPUT)
        tt.add_bel_pin(ram, f"DO[{i}]", f"RAM_DO{i}", PinType.OUTPUT)
    create_switch_matrix(tt, inputs=inputs, outputs=outputs, size=SWITCH_WIRES)


def create_corner_tiletype(chip: Chip) -> None:
    tt = chip.create_tile_type("NULL")
    for c in range(N_CLK):
        tt.create_wire(f"CLK{c}", "TILE_CLK")
        create_clock_ladder(tt, c)
    tt.create_wire("GND", "GND", const_value="GND")
    tt.create_wire("VCC", "VCC", const_value="VCC")
    gnd = tt.create_bel("GND_DRV", "GND_DRV", z=0)
    tt.add_bel_pin(gnd, "GND", "GND", PinType.OUTPUT)
    vcc = tt.create_bel("VCC_DRV", "VCC_DRV", z=1)
    tt.add_bel_pin(vcc, "VCC", "VCC", PinType.OUTPUT)


def tile_type_at(x: int, y: int, *, width: int, height: int) -> str:
    on_side = x in (0, width - 1)
    on_end = y in (0, height - 1)
    if on_side and on_end:
        return "NULL"
    if on_side or on_end:
        return "IO"
    return "BRAM" if y % 15 == 7 else "LOGIC"


def create_nodes(chip: Chip, *, width: int, height: int) -> None:
    switched = {
        (x, y)
        for x in range(width)
        for y in range(height)
        if tile_type_at(x, y, width=width, height=height) != "NULL"
    }
    for y in range(height):
        for x in range(width):
            if (x, y) in switched:
                reached = [
                    (x - dx, y - dy, d)
                    for d, (dx, dy) in DIRECTIONS.items()
                    if (x - dx, y - dy) in switched
                ]
                for i in range(SWITCH_WIRES):
                    neighbours = [NodeWire(nx, ny, f"{d}{i}") for nx, ny, d in reached]
                    chip.add_node([NodeWire(x, y, f"SWITCH{i}"), *neighbours])
            if y != 1:
                for c in range(N_CLK):
                    chip.add_node(clock_node(x, y, c))


def clock_node(x: int, y: int, clock: int) -> list[NodeWire]:
    """Return the clock ladder step into (x, y), which row 0 also takes to row 1."""
    here = NodeWire(x, y, f"CLK{clock}_PREV")
    if y > 0:
        return [NodeWire(x, y - 1, f"CLK{clock}"), here]
    below = NodeWire(x, 1, f"CLK{clock}_PREV")
    if x == 0:
        return [NodeWire(clock + 1, 0, f"GCLK{clock}_OUT"), here, below]
    return [NodeWire(x - 1, 0, f"CLK{clock}"), here, below]


def set_timings(chip: Chip) -> None:
    """Set the delays in ps. The DLATCH gets combinational arcs."""
    set_switch_timing(
        chip,
        {
            "SWINPUT": (80, 5000, 1000),
            "SWOUTPUT": (100, 5000, 800),
            "SWNEIGH": (120, 7000, 1200),
        },
    )
    lut = chip.timing.add_cell_variant(SPEED_GRADE, "LUT6")
    for j in range(LUT_INPUTS):
        lut.add_comb_arc(f"I[{j}]", "F", TimingValue(150 + j * 15))
    dff = chip.timing.add_cell_variant(SPEED_GRADE, "DFF")
    dff.add_setup_hold("CLK", "D", ClockEdge.RISING, TimingValue(150), TimingValue(25))
    dff.add_clock_out("CLK", "Q", ClockEdge.RISING, TimingValue(200))
    dlatch = chip.timing.add_cell_variant(SPEED_GRADE, "DLATCH")
    dlatch.add_comb_arc("D", "Q", TimingValue(180))
    dlatch.add_comb_arc("G", "Q", TimingValue(200))


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate benchmark chipdb")
    parser.add_argument("output", help="Output .bba file path")
    parser.add_argument(
        "--size", default="100x100", help="Grid size NxN (default: 100x100)"
    )
    args = parser.parse_args()

    parts = args.size.lower().split("x")
    width = int(parts[0])
    height = int(parts[1]) if len(parts) > 1 else width
    layout = {
        (x, y): tile_type_at(x, y, width=width, height=height)
        for x in range(width)
        for y in range(height)
    }
    luts = list(layout.values()).count("LOGIC") * SLICES_PER_TILE
    print(f"Grid: {width}x{height}, ~{luts} LUT6s, ~{luts} DFFs/DLATCHes")

    chip = open_chip("example", "EX1", width=width, height=height)
    create_logic_tiletype(chip)
    create_io_tiletype(chip)
    create_bram_tiletype(chip)
    create_corner_tiletype(chip)
    for (x, y), tile_type in layout.items():
        chip.set_tile_type(x, y, tile_type)
    create_nodes(chip, width=width, height=height)
    set_timings(chip)
    write_chip(chip, args.output)


if __name__ == "__main__":
    main()
