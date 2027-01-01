"""The command that adds a device section to a chip database."""

import argparse
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from collections.abc import Callable


class DeviceSectionError(RuntimeError):
    """Raised when the numbers of a chip database contradict its wires or BELs."""


def run(add_section: Callable[[bytes], bytes], *, description: str | None) -> None:
    """Convert the file that the command line names."""
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("chipdb", type=Path, help="Chip database of nextpnr (.bin)")
    parser.add_argument("output", type=Path, help="Chip database with the section")
    args = parser.parse_args()
    args.output.write_bytes(add_section(args.chipdb.read_bytes()))
