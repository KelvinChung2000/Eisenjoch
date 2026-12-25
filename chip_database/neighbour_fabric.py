"""The switch matrix that joins each tile to its eight neighbours, for the synthetic fabrics."""

from typing import TYPE_CHECKING

from chip_database.tile_parts import create_constant_wires, create_wires

if TYPE_CHECKING:
    from collections.abc import Sequence

    from himbaechel_dbgen.chip import TileType

N_CLK = 2
PIP_STRIDE = 6
SPEED_GRADE = "DEFAULT"

DIRECTIONS = {
    "N": (0, -1),
    "NE": (1, -1),
    "E": (1, 0),
    "SE": (1, 1),
    "S": (0, 1),
    "SW": (-1, 1),
    "W": (-1, 0),
    "NW": (-1, -1),
}
"""The X and Y step to each neighbour."""


def create_clock_wires(tt: TileType) -> None:
    create_wires(tt, (f"CLK{c}" for c in range(N_CLK)), "TILE_CLK")


def create_block_clock(tt: TileType, wire: str) -> None:
    """Add the clock wire of a RAM or DSP block, which either tile clock drives."""
    create_clock_wires(tt)
    tt.create_wire(wire, "FF_CLK")
    for c in range(N_CLK):
        tt.create_pip(f"CLK{c}", wire)


def create_global_clock_drivers(tt: TileType) -> None:
    """Let the first IOs of a tile drive the global clocks."""
    for c in range(N_CLK):
        tt.create_wire(f"GCLK{c}_OUT", "GCLK")
        tt.create_pip(f"IO{c}_O", f"GCLK{c}_OUT")


def create_clock_ladder(tt: TileType, clock: int) -> None:
    """Drive a tile clock from the tile before it."""
    tt.create_wire(f"CLK{clock}_PREV", "CLK_ROUTE")
    tt.create_pip(f"CLK{clock}_PREV", f"CLK{clock}")


def _join_neighbours(tt: TileType, size: int) -> None:
    for i in range(size):
        for j, d in enumerate(DIRECTIONS):
            neighbour = f"{d}{(i + j) % size}"
            tt.create_pip(neighbour, f"SWITCH{i}", timing_class="SWNEIGH")
            tt.create_pip(f"SWITCH{i}", neighbour, timing_class="SWNEIGH")


def _join_clocks(tt: TileType, size: int) -> None:
    for c in range(N_CLK):
        if not tt.has_wire(f"CLK{c}"):
            tt.create_wire(f"CLK{c}", "TILE_CLK")
        create_clock_ladder(tt, c)
        for j in range(0, size, PIP_STRIDE):
            tt.create_pip(f"SWITCH{j}", f"CLK{c}")
        tt.create_pip(f"CLK{c}", f"SWITCH{c}")


def create_switch_matrix(
    tt: TileType, *, inputs: Sequence[str], outputs: Sequence[str], size: int
) -> None:
    create_constant_wires(tt)
    create_wires(tt, (f"SWITCH{i}" for i in range(size)), "SWITCH")
    for i in range(size):
        for d in DIRECTIONS:
            tt.create_wire(f"{d}{i}", f"NEIGH_{d}")
    for i, wire in enumerate(inputs):
        for j in range(i % PIP_STRIDE, size, PIP_STRIDE):
            tt.create_pip(f"SWITCH{j}", wire, timing_class="SWINPUT")
    for i, wire in enumerate(outputs):
        for j in range(i % PIP_STRIDE, size, PIP_STRIDE):
            tt.create_pip(wire, f"SWITCH{j}", timing_class="SWINPUT")
    for i in range(size):
        tt.create_pip("GND", f"SWITCH{i}")
        tt.create_pip("VCC", f"SWITCH{i}")
    _join_neighbours(tt, size)
    _join_clocks(tt, size)
    tt.create_group("SWITCHBOX", "SWITCHBOX")
