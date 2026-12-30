"""Wires, BELs, timing and files that the chip database generators share."""

import subprocess
from typing import TYPE_CHECKING

from eisenjoch.chipdb import DeviceSection, add_device_section
from himbaechel_dbgen.chip import Chip, PinType, TileType, TimingValue

from chip_database import FIXTURES, UPSTREAM

if TYPE_CHECKING:
    from collections.abc import Callable, Iterable, Mapping
    from pathlib import Path

BBASM = UPSTREAM / "build/bba/bbasm"


def open_chip(uarch: str, name: str, *, width: int, height: int) -> Chip:
    chip = Chip(uarch, name, width, height)
    chip.strs.read_constids(str(FIXTURES / "constids.inc"))
    chip.read_gfxids(str(FIXTURES / "gfxids.inc"))
    return chip


def write_chip(chip: Chip, output: str) -> None:
    """Write *chip* with every constid in the file, because Eisenjoch has no built-in table."""
    chip.strs.known_id_count = 0
    chip.write_bba(output)


def assemble(bba: Path, *, section: Callable[[bytes], DeviceSection]) -> Path:
    """Assemble *bba* with nextpnr's bbasm, add its device section and return the .bin."""
    output = bba.with_suffix(".bin")
    subprocess.run([BBASM, "--le", bba, output], check=True)
    chip_data = output.read_bytes()
    output.write_bytes(add_device_section(chip_data, section=section(chip_data)))
    return output


def create_wires(tt: TileType, names: Iterable[str], wire_type: str) -> None:
    for name in names:
        tt.create_wire(name, wire_type)


def create_io_wires(tt: TileType, io: str) -> None:
    for pin in ("T", "I", "O", "PAD"):
        tt.create_wire(f"{io}_{pin}", f"IO_{pin}")


def create_io_bel(tt: TileType, io: str, *, z: int) -> None:
    bel = tt.create_bel(io, "IOB", z=z)
    tt.add_bel_pin(bel, "I", f"{io}_I", PinType.INPUT)
    tt.add_bel_pin(bel, "T", f"{io}_T", PinType.INPUT)
    tt.add_bel_pin(bel, "O", f"{io}_O", PinType.OUTPUT)
    tt.add_bel_pin(bel, "PAD", f"{io}_PAD", PinType.INOUT)


def create_constant_wires(tt: TileType) -> None:
    for net in ("GND", "VCC"):
        tt.create_wire(net, net, const_value=net)


def create_constant_drivers(tt: TileType, *, suffix: str = "") -> None:
    """Add the BELs that drive the packer's constant nets onto `GND` and `VCC` plus *suffix*."""
    for z, net in enumerate(("GND", "VCC")):
        driver = tt.create_bel(f"{net}_DRV", f"{net}_DRV", z=z)
        tt.add_bel_pin(driver, net, f"{net}{suffix}", PinType.OUTPUT)


def create_null_tile(chip: Chip) -> None:
    tt = chip.create_tile_type("NULL")
    create_constant_wires(tt)
    create_constant_drivers(tt)


def set_pip_timing(
    chip: Chip,
    delays: Mapping[str, tuple[int, int, int]],
    *,
    speed_grade: str = "DEFAULT",
) -> None:
    """Set the delay in ps, input capacitance and output resistance of each PIP class."""
    timing = chip.set_speed_grades([speed_grade])
    for name, (delay, capacitance, resistance) in delays.items():
        timing.set_pip_class(
            grade=speed_grade,
            name=name,
            delay=TimingValue(delay),
            in_cap=TimingValue(capacitance),
            out_res=TimingValue(resistance),
        )
