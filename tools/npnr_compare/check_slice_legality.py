#!/usr/bin/env python3
"""Count example-uarch slice legality violations in a placed JSON.

Mirrors upstream `slice_valid` (`himbaechel/uarch/example/example.cc`): a slice
holding a LUT and an FF is legal only if the FF's D net is that LUT's F net, or
the LUT's I3 is unused. A constant-tied I3 counts as used after
`replace_constants`, and every LUT4 here ties I[3] to '0', so only the first rule applies.

Usage: check_slice_legality.py <placed.json> [...]
Exit status is nonzero if any input has an illegal slice.
"""

import collections
import json
import re
import sys

BEL_RE = re.compile(r"(X\d+Y\d+)/L(\d+)_(LUT|FF)")


def check(path):
    with open(path) as f:
        top = json.load(f)["modules"]["top"]
    cells = top["cells"]

    slots = collections.defaultdict(dict)
    unplaced = 0
    for cell in cells.values():
        bel = cell.get("attributes", {}).get("NEXTPNR_BEL")
        if not bel:
            unplaced += 1
            continue
        m = BEL_RE.match(bel)
        if m:
            slots[(m.group(1), m.group(2))][m.group(3)] = cell

    shared = [v for v in slots.values() if "LUT" in v and "FF" in v]
    ok = bad = 0
    for slot in shared:
        lut, ff = slot["LUT"], slot["FF"]
        i_bus = lut["connections"].get("I") or []
        i3_unused = len(i_bus) < 4 or i_bus[3] is None
        if lut["connections"].get("F") == ff["connections"].get("D") or i3_unused:
            ok += 1
        else:
            bad += 1

    ndff = sum(1 for c in cells.values() if c["type"] == "DFF")
    print(f"{path}")
    print(f"  DFFs {ndff}, slices with LUT+FF {len(shared)}, unplaced {unplaced}")
    print(f"  legal {ok}   ILLEGAL {bad}")
    return bad


if __name__ == "__main__":
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    sys.exit(1 if sum(check(p) for p in sys.argv[1:]) else 0)
