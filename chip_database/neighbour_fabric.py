"""The switch matrix that joins each tile to its eight neighbours, for the synthetic fabrics."""

from typing import TYPE_CHECKING

from himbaechel_dbgen.chip import Chip, PinType, TileType, TimingValue

from chip_database import FIXTURES

if TYPE_CHECKING:
    from collections.abc import Iterable, Sequence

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


def open_chip(uarch: str, name: str, *, width: int, height: int) -> Chip:
    chip = Chip(uarch, name, width, height)
    chip.strs.read_constids(str(FIXTURES / "constids.inc"))
    chip.read_gfxids(str(FIXTURES / "gfxids.inc"))
    return chip


def write_chip(chip: Chip, output: str) -> None:
    """Write *chip* with every constid in the file, because Eisenjoch has no built-in table."""
    chip.strs.known_id_count = 0
    chip.write_bba(output)


def create_wires(tt: TileType, names: Iterable[str], wire_type: str) -> None:
    for name in names:
        tt.create_wire(name, wire_type)


def create_clock_wires(tt: TileType) -> None:
    create_wires(tt, (f"CLK{c}" for c in range(N_CLK)), "TILE_CLK")


def create_block_clock(tt: TileType, wire: str) -> None:
    """Add the clock wire of a RAM or DSP block, which either tile clock drives."""
    create_clock_wires(tt)
    tt.create_wire(wire, "FF_CLK")
    for c in range(N_CLK):
        tt.create_pip(f"CLK{c}", wire)


def create_io_wires(tt: TileType, io: str) -> None:
    for pin in ("T", "I", "O", "PAD"):
        tt.create_wire(f"{io}_{pin}", f"IO_{pin}")


def create_io_bel(tt: TileType, io: str, *, z: int) -> None:
    bel = tt.create_bel(io, "IOB", z=z)
    tt.add_bel_pin(bel, "I", f"{io}_I", PinType.INPUT)
    tt.add_bel_pin(bel, "T", f"{io}_T", PinType.INPUT)
    tt.add_bel_pin(bel, "O", f"{io}_O", PinType.OUTPUT)
    tt.add_bel_pin(bel, "PAD", f"{io}_PAD", PinType.INOUT)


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
    tt.create_wire("GND", "GND", const_value="GND")
    tt.create_wire("VCC", "VCC", const_value="VCC")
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


def set_switch_timing(chip: Chip, delays: dict[str, tuple[int, int, int]]) -> None:
    """Set the delay in ps, input capacitance and output resistance of each PIP class."""
    timing = chip.set_speed_grades([SPEED_GRADE])
    for name, (delay, capacitance, resistance) in delays.items():
        timing.set_pip_class(
            grade=SPEED_GRADE,
            name=name,
            delay=TimingValue(delay),
            in_cap=TimingValue(capacitance),
            out_res=TimingValue(resistance),
        )
