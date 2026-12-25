"""Generate the synthetic fabric shared by nextpnr and eisenjoch.

Reuses upstream's `example_arch_gen.py` apart from the grid size: the C++ `example`
uarch has its bel types, wire names and constids compiled in, so only that exact
fabric loads in both tools.
"""

import os
import sys
from importlib import import_module
from pathlib import Path
from typing import Annotated, Any

import typer

if "EISENJOCH_UPSTREAM" not in os.environ:
    sys.exit(
        "Set EISENJOCH_UPSTREAM to the patched nextpnr checkout that "
        "tools/npnr_compare/README.md describes."
    )
HIMBAECHEL = Path(os.environ["EISENJOCH_UPSTREAM"]) / "himbaechel"
EXAMPLE_DIR = HIMBAECHEL / "uarch/example"

sys.path[:0] = [str(HIMBAECHEL), str(EXAMPLE_DIR)]
upstream: Any = import_module("example_arch_gen")


def tile_type(x: int, y: int, *, last: int) -> str:
    if x in {0, last}:
        return "IO" if 0 < y < last else "NULL"
    if y in {0, last}:
        return "IO"
    return "BRAM" if y % 15 == 7 else "LOGIC"


def main(
    out: Path,
    *,
    size: Annotated[int, typer.Option(help="Grid side")] = 12,
    known_id_count: Annotated[
        int | None,
        typer.Option(help="0 embeds every constid. C++ expects ids 1..N absent."),
    ] = None,
) -> None:
    """Upstream `main()` with the grid size and the constid policy as options."""
    upstream.X = upstream.Y = size
    chip = upstream.Chip("example", "EX1", size, size)
    chip.strs.read_constids(str(EXAMPLE_DIR / "constids.inc"))
    chip.read_gfxids(str(EXAMPLE_DIR / "gfxids.inc"))
    upstream.create_logic_tiletype(chip)
    upstream.create_io_tiletype(chip)
    upstream.create_bram_tiletype(chip)
    upstream.create_corner_tiletype(chip)
    for x in range(size):
        for y in range(size):
            chip.set_tile_type(x, y, tile_type(x, y, last=size - 1))
    upstream.create_nodes(chip)
    upstream.set_timings(chip)
    if known_id_count is not None:
        chip.strs.known_id_count = known_id_count
    chip.write_bba(str(out))


if __name__ == "__main__":
    typer.run(main)
