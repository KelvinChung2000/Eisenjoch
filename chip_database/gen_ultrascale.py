"""Generate a simplified UltraScale chipdb that matches an ISPD 2016 design.scl.

The architecture follows DREAMPlaceFPGA-PL (Rajarathnam et al., ISPD'23). The column
layout comes from the reference design.scl, and NULL tiles fill its gaps.
"""

import argparse
from collections import Counter
from pathlib import Path

from himbaechel_dbgen.chip import Chip, ClockEdge, NodeWire, PinType, TimingValue

from chip_database import ROOT
from chip_database.neighbour_fabric import (
    DIRECTIONS,
    N_CLK,
    SPEED_GRADE,
    create_block_clock,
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

DEFAULT_SCL = ROOT / "benchmark/ispd/extracted/2016/FPGA01/FPGA01/design.scl"

LUT_K = 6
N_LUT_PER_SLICE = 16
N_FF_PER_SLICE = 16

DSP_A_WIDTH = 30
DSP_B_WIDTH = 18
DSP_P_WIDTH = 48
BRAM_ADDR_WIDTH = 15
BRAM_DATA_WIDTH = 36

N_IO_PER_TILE = 64

SWITCH_WIRES = 96
EMPTY_TILE_SWITCH_WIRES = 32


def parse_scl_sitemap(scl: Path) -> tuple[int, int, dict[tuple[int, int], str]]:
    """Return the width, the height and the SLICE, DSP, BRAM or IO of each used cell."""
    sites = {}
    width = height = 0
    in_map = False
    for line in scl.read_text().splitlines():
        match line.split():
            case ["SITEMAP", x, y, *_]:
                width, height = int(x), int(y)
                in_map = True
            case ["END", "SITEMAP", *_]:
                in_map = False
            case [x, y, site, *_] if in_map:
                sites[int(x), int(y)] = site
    return width, height, sites


def create_slice_tiletype(chip: Chip) -> None:
    tt = chip.create_tile_type("SLICE")
    inputs, outputs = [], []

    create_clock_wires(tt)

    for i in range(N_LUT_PER_SLICE):
        for j in range(LUT_K):
            tt.create_wire(f"L{i}_I{j}", "LUT_INPUT")
            inputs.append(f"L{i}_I{j}")
        tt.create_wire(f"L{i}_O", "LUT_OUT")
        outputs.append(f"L{i}_O")
        lut = tt.create_bel(f"L{i}_LUT", "LUT6", z=i)
        for j in range(LUT_K):
            tt.add_bel_pin(lut, f"I[{j}]", f"L{i}_I{j}", PinType.INPUT)
        tt.add_bel_pin(lut, "F", f"L{i}_O", PinType.OUTPUT)

    for i in range(N_FF_PER_SLICE):
        tt.create_wire(f"F{i}_D", "FF_DATA")
        tt.create_wire(f"F{i}_Q", "FF_OUT")
        tt.create_wire(f"F{i}_CLK", "FF_CLK")
        outputs.append(f"F{i}_Q")

        ble = i // 2
        tt.create_pip(f"L{ble * 2}_O", f"F{i}_D")
        tt.create_pip(f"L{ble * 2 + 1}_O", f"F{i}_D")
        tt.create_wire(f"F{i}_D_IN", "FF_DATA")
        inputs.append(f"F{i}_D_IN")
        tt.create_pip(f"F{i}_D_IN", f"F{i}_D")

        half = i // (N_FF_PER_SLICE // N_CLK)
        tt.create_pip(f"CLK{half}", f"F{i}_CLK")

        ff = tt.create_bel(f"F{i}_FF", "FDRE", z=N_LUT_PER_SLICE + i)
        tt.add_bel_pin(ff, "D", f"F{i}_D", PinType.INPUT)
        tt.add_bel_pin(ff, "CLK", f"F{i}_CLK", PinType.INPUT)
        tt.add_bel_pin(ff, "Q", f"F{i}_Q", PinType.OUTPUT)

    tt.create_wire("CARRY_CI", "CARRY_IN")
    tt.create_wire("CARRY_CO", "CARRY_OUT")
    inputs.append("CARRY_CI")
    outputs.append("CARRY_CO")
    carry = tt.create_bel("CARRY", "CARRY8", z=N_LUT_PER_SLICE + N_FF_PER_SLICE)
    tt.add_bel_pin(carry, "CI", "CARRY_CI", PinType.INPUT)
    tt.add_bel_pin(carry, "CO", "CARRY_CO", PinType.OUTPUT)

    create_switch_matrix(tt, inputs=inputs, outputs=outputs, size=SWITCH_WIRES)


def create_dsp_tiletype(chip: Chip) -> None:
    tt = chip.create_tile_type("DSP")
    inputs = [f"DSP_A{i}" for i in range(DSP_A_WIDTH)]
    inputs += [f"DSP_B{i}" for i in range(DSP_B_WIDTH)]
    outputs = [f"DSP_P{i}" for i in range(DSP_P_WIDTH)]
    create_wires(tt, inputs + outputs, "DSP_DATA")
    create_block_clock(tt, "DSP_CLK")

    dsp = tt.create_bel("DSP", "DSP48E2", z=0)
    tt.add_bel_pin(dsp, "CLK", "DSP_CLK", PinType.INPUT)
    for i in range(DSP_A_WIDTH):
        tt.add_bel_pin(dsp, f"A[{i}]", f"DSP_A{i}", PinType.INPUT)
    for i in range(DSP_B_WIDTH):
        tt.add_bel_pin(dsp, f"B[{i}]", f"DSP_B{i}", PinType.INPUT)
    for i in range(DSP_P_WIDTH):
        tt.add_bel_pin(dsp, f"P[{i}]", f"DSP_P{i}", PinType.OUTPUT)

    create_switch_matrix(tt, inputs=inputs, outputs=outputs, size=SWITCH_WIRES)


def create_bram_tiletype(chip: Chip) -> None:
    tt = chip.create_tile_type("BRAM")
    inputs = [f"RAM_A{i}" for i in range(BRAM_ADDR_WIDTH)]
    inputs += [f"RAM_DI{i}" for i in range(BRAM_DATA_WIDTH)]
    inputs += [f"RAM_WE{i}" for i in range(BRAM_DATA_WIDTH // 8 + 1)]
    outputs = [f"RAM_DO{i}" for i in range(BRAM_DATA_WIDTH)]
    create_wires(tt, inputs, "RAM_IN")
    create_wires(tt, outputs, "RAM_OUT")
    create_block_clock(tt, "RAM_CLK")

    ram = tt.create_bel("BRAM", "RAMB36E2", z=0)
    tt.add_bel_pin(ram, "CLK", "RAM_CLK", PinType.INPUT)
    for i in range(BRAM_ADDR_WIDTH):
        tt.add_bel_pin(ram, f"ADDR[{i}]", f"RAM_A{i}", PinType.INPUT)
    for i in range(BRAM_DATA_WIDTH):
        tt.add_bel_pin(ram, f"DI[{i}]", f"RAM_DI{i}", PinType.INPUT)
        tt.add_bel_pin(ram, f"DO[{i}]", f"RAM_DO{i}", PinType.OUTPUT)
    for i in range(BRAM_DATA_WIDTH // 8 + 1):
        tt.add_bel_pin(ram, f"WE[{i}]", f"RAM_WE{i}", PinType.INPUT)

    create_switch_matrix(tt, inputs=inputs, outputs=outputs, size=SWITCH_WIRES)


def create_io_tiletype(chip: Chip) -> None:
    tt = chip.create_tile_type("IO")
    inputs, outputs = [], []
    create_clock_wires(tt)
    for i in range(N_IO_PER_TILE):
        create_io_wires(tt, f"IO{i}")
        inputs += [f"IO{i}_T", f"IO{i}_I"]
        outputs.append(f"IO{i}_O")
        create_io_bel(tt, f"IO{i}", z=i)
    create_global_clock_drivers(tt)
    create_switch_matrix(tt, inputs=inputs, outputs=outputs, size=SWITCH_WIRES)


def create_null_tiletype(chip: Chip) -> None:
    tt = chip.create_tile_type("NULL")
    create_switch_matrix(tt, inputs=[], outputs=[], size=EMPTY_TILE_SWITCH_WIRES)


def create_tieoff_tiletype(chip: Chip) -> None:
    """Create the tile of the GND_DRV and VCC_DRV BELs, which drive the packer's constants."""
    tt = chip.create_tile_type("TIEOFF")
    outputs = ["GND_DRV_OUT", "VCC_DRV_OUT"]
    create_wires(tt, outputs, "TIEOFF_OUT")
    for z, net in enumerate(("GND", "VCC")):
        driver = tt.create_bel(f"{net}_DRV", f"{net}_DRV", z=z)
        tt.add_bel_pin(driver, net, f"{net}_DRV_OUT", PinType.OUTPUT)
    create_switch_matrix(tt, inputs=[], outputs=outputs, size=EMPTY_TILE_SWITCH_WIRES)


def switch_wires_of(tile_type: str | None) -> int:
    """Return the number of switch wires of a tile, or 0 outside the grid."""
    if tile_type is None:
        return 0
    return EMPTY_TILE_SWITCH_WIRES if tile_type in ("NULL", "TIEOFF") else SWITCH_WIRES


def create_nodes(chip: Chip, layout: dict[tuple[int, int], str]) -> None:
    """Join the switch wires of neighbours and the clock ladders, row by row."""
    for (x, y), tile_type in sorted(layout.items(), key=lambda tile: tile[0][::-1]):
        reached = [
            (x - dx, y - dy, d, switch_wires_of(layout.get((x - dx, y - dy))))
            for d, (dx, dy) in DIRECTIONS.items()
        ]
        for i in range(switch_wires_of(tile_type)):
            node = [
                NodeWire(nx, ny, f"{d}{i}") for nx, ny, d, size in reached if i < size
            ]
            if node:
                chip.add_node([NodeWire(x, y, f"SWITCH{i}"), *node])
        for c in range(N_CLK):
            here = NodeWire(x, y, f"CLK{c}_PREV")
            if y > 0:
                chip.add_node([NodeWire(x, y - 1, f"CLK{c}"), here])
            elif x == c + 1 and tile_type == "IO":
                chip.add_node([NodeWire(x, 0, f"GCLK{c}_OUT"), here])


def set_timings(chip: Chip) -> None:
    """Set the delays in ps.

    The ISPD converter emits DFF and DLATCH cells, which become FDRE at load time. The
    CARRY8, DSP48E2 and RAMB36E2 delays are placeholders.
    """
    set_switch_timing(chip, {"SWINPUT": (80, 5000, 1000), "SWNEIGH": (120, 7000, 1200)})
    for inputs in range(1, LUT_K + 1):
        lut = chip.timing.add_cell_variant(SPEED_GRADE, f"LUT{inputs}")
        for j in range(LUT_K):
            lut.add_comb_arc(f"I[{j}]", "F", TimingValue(150 + j * 15))
    for ff_name in ("FDRE", "DFF"):
        ff = chip.timing.add_cell_variant(SPEED_GRADE, ff_name)
        ff.add_setup_hold(
            "CLK", "D", ClockEdge.RISING, TimingValue(150), TimingValue(25)
        )
        ff.add_clock_out("CLK", "Q", ClockEdge.RISING, TimingValue(200))
    latch = chip.timing.add_cell_variant(SPEED_GRADE, "DLATCH")
    latch.add_comb_arc("D", "Q", TimingValue(180))
    latch.add_comb_arc("CLK", "Q", TimingValue(200))
    carry = chip.timing.add_cell_variant(SPEED_GRADE, "CARRY8")
    carry.add_comb_arc("CI", "CO", TimingValue(60))
    dsp = chip.timing.add_cell_variant(SPEED_GRADE, "DSP48E2")
    dsp.add_clock_out("CLK", "P[0]", ClockEdge.RISING, TimingValue(800))
    bram = chip.timing.add_cell_variant(SPEED_GRADE, "RAMB36E2")
    bram.add_clock_out("CLK", "DO[0]", ClockEdge.RISING, TimingValue(900))


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Generate Ultrascale-like chipdb from design.scl"
    )
    parser.add_argument("output", help="Output .bba file")
    parser.add_argument(
        "--scl",
        type=Path,
        default=DEFAULT_SCL,
        help="Reference design.scl to read SITEMAP from",
    )
    args = parser.parse_args()

    width, height, sites = parse_scl_sitemap(args.scl)
    counts = Counter(sites.values())
    print(f"Grid: {width} x {height} ({width * height} cells)")
    for site in ("SLICE", "DSP", "BRAM", "IO"):
        print(f"  {site:>5}: {counts[site]} tiles")
    print(f"  NULL : {width * height - counts.total()} tiles (gap-fill)")
    print(
        f"Resource budget: "
        f"LUT={counts['SLICE'] * N_LUT_PER_SLICE} "
        f"FF={counts['SLICE'] * N_FF_PER_SLICE} "
        f"DSP={counts['DSP']} "
        f"BRAM={counts['BRAM']} "
        f"IO={counts['IO'] * N_IO_PER_TILE}"
    )

    chip = open_chip("ultrascale", "ULTRASCALE", width=width, height=height)
    create_slice_tiletype(chip)
    create_dsp_tiletype(chip)
    create_bram_tiletype(chip)
    create_io_tiletype(chip)
    create_null_tiletype(chip)
    create_tieoff_tiletype(chip)

    layout = {
        (x, y): sites.get((x, y), "NULL") for x in range(width) for y in range(height)
    }
    tieoff = next((xy for xy, tile_type in layout.items() if tile_type == "NULL"), None)
    if tieoff is None:
        raise RuntimeError(
            "No NULL tile is free for the TIEOFF tile. Use a design.scl with a gap."
        )
    layout[tieoff] = "TIEOFF"
    print(f"  TIEOFF: 1 tile at {tieoff}")
    for (x, y), tile_type in layout.items():
        chip.set_tile_type(x, y, tile_type)

    print("Building nodes...")
    create_nodes(chip, layout)
    print("Setting timings...")
    set_timings(chip)
    print(f"Writing BBA to {args.output}...")
    write_chip(chip, args.output)
    print("Done.")


if __name__ == "__main__":
    main()
