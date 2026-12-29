#!/usr/bin/env python3
"""Count example-uarch slice legality violations in a placed JSON.

Mirrors upstream `slice_valid` (`himbaechel/uarch/example/example.cc`): a slice
holding a LUT and an FF is legal only if the FF's D net is that LUT's F net, or
the LUT's I3 is unused. A constant-tied I3 counts as used after `replace_constants`.

Usage: check_slice_legality.py <placed.json> [...]
Exit status is nonzero if any input has an illegal slice.
"""

import json
import re
import sys
from collections import defaultdict
from pathlib import Path
from typing import Any

SLICE_BEL = re.compile(r"(X\d+Y\d+/L\d+)_(LUT|FF)")

type Cell = dict[str, Any]


def is_legal(lut: Cell, ff: Cell) -> bool:
    inputs = lut["connections"].get("I") or []
    i3_unused = len(inputs) < 4 or inputs[3] is None
    return i3_unused or lut["connections"].get("F") == ff["connections"].get("D")


def count_illegal(path: Path) -> int:
    cells = json.loads(path.read_text())["modules"]["top"]["cells"].values()
    bels = [cell.get("attributes", {}).get("NEXTPNR_BEL") for cell in cells]
    slices: dict[str, dict[str, Cell]] = defaultdict(dict)
    for cell, bel in zip(cells, bels, strict=True):
        if bel and (match := SLICE_BEL.match(bel)):
            slices[match[1]][match[2]] = cell

    shared = [each for each in slices.values() if len(each) == 2]
    legal = sum(is_legal(each["LUT"], each["FF"]) for each in shared)
    flip_flops = sum(cell["type"] == "DFF" for cell in cells)
    unplaced = sum(not bel for bel in bels)
    print(path)
    print(f"  DFFs {flip_flops}, slices with LUT+FF {len(shared)}, unplaced {unplaced}")
    print(f"  legal {legal}   ILLEGAL {len(shared) - legal}")
    return len(shared) - legal


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    sys.exit(sum(count_illegal(Path(name)) for name in sys.argv[1:]) > 0)
