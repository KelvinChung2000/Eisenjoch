"""The command that adds a device section to a chip database."""

import argparse
from pathlib import Path
from typing import TYPE_CHECKING

from eisenjoch.chipdb import add_device_section

if TYPE_CHECKING:
    from collections.abc import Callable

    from eisenjoch.chipdb import DeviceSection


class DeviceSectionError(RuntimeError):
    """Raised when the numbers of a chip database contradict its wires or BELs."""


def run(section: Callable[[bytes], DeviceSection], *, description: str | None) -> None:
    """Convert the file that the command line names."""
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("chipdb", type=Path, help="Chip database of nextpnr (.bin)")
    parser.add_argument("output", type=Path, help="Chip database with the section")
    args = parser.parse_args()
    chip_data = args.chipdb.read_bytes()
    args.output.write_bytes(add_device_section(chip_data, section=section(chip_data)))
