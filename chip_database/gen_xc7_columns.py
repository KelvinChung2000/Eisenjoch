"""Column composites for paper-scale XC7 benchmark fabrics.

A composite is one tile that holds a row of prjxray tiles, such as a CLB pair with its INT tiles.
"""

import math
from collections import Counter, defaultdict
from dataclasses import dataclass, replace
from typing import TYPE_CHECKING, Self

from chip_database.prjxray import (
    BRAM_TYPES,
    CLB_TYPES,
    DSP_TYPES,
    INT_TYPES,
    PipStats,
    TileConnection,
    TileGrid,
    add_xray_pips,
    require_tile_type,
    routing_class,
    wire_type,
)
from chip_database.tile_parts import create_constant_wires
from chip_database.xc7_nodes import Grid
from chip_database.xc7_sites import (
    BUFG_SITES,
    RESOURCE_SITES,
    SLICE_LETTERS,
    SLICE_SITES,
    SLICE_Z_SLOTS,
    add_bufg_bel,
    add_site_bel,
    add_slice_bels,
    bel_types_of,
    site_wires,
)
from chip_database.xc7_tiles import (
    RELAY_LANES,
    RELAY_MESHES,
    TileContents,
    add_relay_mesh,
    all_relay_wires,
)

if TYPE_CHECKING:
    from collections.abc import Iterable, Iterator, Mapping
    from pathlib import Path

    from himbaechel_dbgen.chip import Chip, TileType

FILLER_TYPES = frozenset({"VBRK", "VFRAME", "CLK_FEED"})
"""Tiles without sites that carry the taps of the LH long wires.

Without them an LH wire cannot cross a DSP or BRAM column.
"""


@dataclass(frozen=True, kw_only=True)
class Targets:
    lut: int
    ff: int
    bram18: int
    dsp: int

    @classmethod
    def of(cls, tilegrid: TileGrid) -> Self:
        """Return the resources of a device."""
        counts = Counter(tile["type"] for tile in tilegrid.values())
        clb = sum(counts[t] for t in CLB_TYPES)
        return cls(
            lut=clb * 8,
            ff=clb * 16,
            bram18=sum(counts[t] for t in BRAM_TYPES) * 2,
            dsp=sum(counts[t] for t in DSP_TYPES) * 2,
        )

    @classmethod
    def parse(cls, text: str) -> Targets:
        """Read `lut=N,dsp=N`. A resource without a value keeps that of the paper."""
        pairs = (part.split("=", 1) for part in text.split(","))
        return replace(
            PAPER_TARGETS, **{key.strip().lower(): int(value) for key, value in pairs}
        )


PAPER_TARGETS = Targets(lut=538000, ff=1075000, bram18=1728, dsp=768)


@dataclass(frozen=True)
class Member:
    tile_type: str
    dx: int
    dy: int = 0


@dataclass(frozen=True)
class CompositeSpec:
    name: str
    members: tuple[Member, ...]


@dataclass(frozen=True)
class Composite:
    spec: CompositeSpec
    contents: TileContents
    member_wires: list[dict[str, str]]
    """For each member, the composite wire of each prjxray wire."""

    def internal_pairs(
        self, tileconn: Iterable[TileConnection]
    ) -> Iterator[tuple[tuple[str, str], tuple[str, str]]]:
        """Yield the prjxray and the composite names of each wire pair between two members."""
        members = _members_by_type([self.spec])
        for conn in tileconn:
            for _, a_index, a in members[conn.a]:
                for _, b_index, b in members[conn.b]:
                    if (a.dx + conn.dx, a.dy + conn.dy) != (b.dx, b.dy):
                        continue
                    a_wires, b_wires = (
                        self.member_wires[a_index],
                        self.member_wires[b_index],
                    )
                    for wire_a, wire_b in conn.wire_pairs:
                        if wire_a in a_wires and wire_b in b_wires:
                            yield (wire_a, wire_b), (a_wires[wire_a], b_wires[wire_b])


def _members_by_type(
    specs: Iterable[CompositeSpec],
) -> Mapping[str, list[tuple[str, int, Member]]]:
    members = defaultdict(list)
    for spec in specs:
        for index, member in enumerate(spec.members):
            members[member.tile_type].append((spec.name, index, member))
    return members


@dataclass(frozen=True)
class ColumnPlan:
    height: int
    n_clb: int
    n_bram: int
    n_dsp: int

    @property
    def capacity(self) -> dict[str, int]:
        return {
            "LUT6": 8 * self.height * self.n_clb,
            "DFF": 16 * self.height * self.n_clb,
            "BRAM18E1": 2 * self.height * self.n_bram,
            "DSP48E1": 2 * self.height * self.n_dsp,
        }

    def layout(self) -> list[str]:
        """Return the columns from left to right, the DSP and BRAM ones evenly spread."""
        layout = ["CLB"] * self.n_clb
        others = ["DSP"] * self.n_dsp + ["BRAM"] * self.n_bram
        spacing = max(1, math.floor(self.n_clb / (len(others) + 1)))
        for inserted, kind in enumerate(others):
            layout.insert((inserted + 1) * spacing + inserted, kind)
        return layout

    def grid(self) -> Grid:
        """Return the columns between two IOB columns, with the BUFG tile on the far right.

        The BUFG column is mostly NULL, so it must not separate two composite columns.
        """
        columns = ["IOB_W", *self.layout(), "IOB_E"]
        types = {
            (x, y): kind for x, kind in enumerate(columns) for y in range(self.height)
        }
        for y in range(self.height):
            types[len(columns), y] = "CLK_BUFG" if y == self.height // 2 else "NULL"
        return Grid(len(columns) + 1, self.height, types)


def solve_columns(targets: Targets, *, heights: range, max_excess: float) -> ColumnPlan:
    """Return the plan nearest to a square that meets *targets* and stays below *max_excess*."""
    candidates = []
    for height in heights:
        plan = ColumnPlan(
            height=height,
            n_clb=math.ceil(targets.lut / (8 * height)),
            n_bram=math.ceil(targets.bram18 / (2 * height)),
            n_dsp=math.ceil(targets.dsp / (2 * height)),
        )
        capacity = plan.capacity
        lut = capacity["LUT6"] - targets.lut
        bram = capacity["BRAM18E1"] - targets.bram18
        dsp = capacity["DSP48E1"] - targets.dsp
        excess = lut / targets.lut + bram / targets.bram18 + dsp / targets.dsp
        if excess > max_excess:
            continue
        columns = plan.n_clb + plan.n_bram + plan.n_dsp + 3
        squareness = abs(columns / height - 1.0)
        score = (squareness, excess, height * columns, lut, bram, dsp, columns)
        candidates.append((score, plan))
    if not candidates:
        raise RuntimeError(
            f"No column height in {heights} meets {targets}. Change the targets."
        )
    return min(candidates, key=lambda candidate: candidate[0])[1]


def solve_paper_scale(targets: Targets = PAPER_TARGETS) -> ColumnPlan:
    return solve_columns(targets, heights=range(64, 513), max_excess=0.20)


def solve_standard_scale(
    tilegrid: TileGrid, targets: Targets | None = None
) -> ColumnPlan:
    tallest = max(tile["grid_y"] for tile in tilegrid.values()) + 1
    return solve_columns(
        targets or Targets.of(tilegrid), heights=range(16, tallest + 1), max_excess=0.30
    )


def _by_row(grid: Grid) -> list[tuple[tuple[int, int], str]]:
    return sorted(grid.types.items(), key=lambda tile: (tile[0][1], tile[0][0]))


def _discover_clb(grid: Grid, xray: Path) -> CompositeSpec:
    for (x, y), _ in _by_row(grid):
        match [grid.types.get((x + i, y)) for i in range(4)]:
            case [str(left), "INT_L", "INT_R", str(right)] if {
                left,
                right,
            } <= CLB_TYPES:
                slices = {
                    site["type"]
                    for clb in (left, right)
                    for site in require_tile_type(xray, clb)["sites"]
                }
                if "SLICEM" in slices:
                    types = (left, "INT_L", "INT_R", right)
                    return CompositeSpec(
                        "CLB", tuple(Member(t, i) for i, t in enumerate(types))
                    )
    raise RuntimeError("The tilegrid has no CLB, INT_L, INT_R, CLB row with a SLICEM.")


def _discover_resource(
    grid: Grid, name: str, resource_types: frozenset[str]
) -> CompositeSpec:
    """Return the span from a resource tile to its INT tiles, with the filler tiles between them."""
    for (x, y), tile_type in _by_row(grid):
        if tile_type not in resource_types:
            continue
        for radius in range(1, 5):
            span = [
                (dx, grid.types.get((x + dx, y), ""))
                for dx in range(-radius, radius + 1)
            ]
            if {t for _, t in span} >= INT_TYPES:
                kept = {tile_type} | INT_TYPES | FILLER_TYPES
                return CompositeSpec(
                    name,
                    tuple(
                        Member(t, dx)
                        for dx, t in span
                        if t in kept or ("INTERFACE" in t and not t.startswith("IO_"))
                    ),
                )
    raise RuntimeError(
        f"The tilegrid has no {name} tile within 4 columns of INT_L and INT_R."
    )


def discover_composites(grid: Grid, xray: Path) -> list[CompositeSpec]:
    return [
        _discover_clb(grid, xray),
        _discover_resource(grid, "BRAM", BRAM_TYPES),
        _discover_resource(grid, "DSP", DSP_TYPES),
    ]


def create_composite(
    chip: Chip, xray: Path, spec: CompositeSpec, tileconn: Iterable[TileConnection]
) -> Composite:
    tt = chip.create_tile_type(spec.name)
    member_data = [require_tile_type(xray, member.tile_type) for member in spec.members]
    member_wires = []
    for index, data in enumerate(member_data):
        member_wires.append({wire: f"M{index}_{wire}" for wire in data["wires"]})
        for wire, renamed in member_wires[-1].items():
            tt.create_wire(renamed, wire_type(wire))
    create_constant_wires(tt)

    stats = PipStats()
    for data, wires in zip(member_data, member_wires, strict=True):
        stats += add_xray_pips(
            tt, data, classify=routing_class, rename=wires.__getitem__
        )
    contents = TileContents(wires={"GND", "VCC", *all_relay_wires()}, pip_stats=stats)
    for wires in member_wires:
        contents.wires.update(wires.values())
    composite = Composite(spec, contents, member_wires)
    for _, (a, b) in composite.internal_pairs(tileconn):
        tt.create_pip(a, b)
        tt.create_pip(b, a)
    _add_composite_bels(tt, xray, composite)
    tt.create_group("SWITCHBOX", "SWITCHBOX")
    _add_clock_relays(tt, contents.wires)
    return composite


def _add_clock_relays(tt: TileType, wires: set[str]) -> None:
    """Add both relay meshes, and let the OUT mesh drive the clock wires of a CLB."""
    for lane in range(RELAY_LANES):
        for mesh in RELAY_MESHES:
            relays = add_relay_mesh(tt, mesh, lane)
            for tap in (f"M1_GCLK_L_B{lane}", f"M2_GCLK_B{lane}"):
                if mesh == "OUT" and tap in wires:
                    for relay in relays:
                        tt.create_pip(relay, tap)


def _add_composite_bels(tt: TileType, xray: Path, composite: Composite) -> None:
    """Add the BELs of each member. A CLB keeps one SLICEL and one SLICEM, with two DFFs a LUT."""
    bels = composite.contents.bels
    slices = set(SLICE_SITES) if composite.spec.name == "CLB" else set()
    z = 0
    for index, member in enumerate(composite.spec.members):
        rename = composite.member_wires[index].__getitem__
        for site_index, site in enumerate(
            require_tile_type(xray, member.tile_type)["sites"]
        ):
            site_type = site["type"]
            if site_type in slices:
                slices.remove(site_type)
                add_slice_bels(tt, site_wires(site, rename), z=z, ffs=2, latch=False)
                bels["LUT6"] += len(SLICE_LETTERS)
                bels["DFF"] += 2 * len(SLICE_LETTERS)
                z += SLICE_Z_SLOTS
            elif site_type in RESOURCE_SITES:
                for bel_type in bel_types_of(site_type):
                    suffix = f"M{index}_{site_index}_{bel_type}"
                    wires = site_wires(site, rename)
                    add_site_bel(tt, site, wires, z=z, bel_type=bel_type, suffix=suffix)
                    bels[bel_type] += 1
                    z += 1
            elif site_type in BUFG_SITES:
                add_bufg_bel(tt, site, site_wires(site, rename), z=z)
                bels["BUFG"] += 1
                z += 1


def composite_tileconn(
    specs: Iterable[CompositeSpec], tileconn: Iterable[TileConnection]
) -> list[TileConnection]:
    """Return the wire pairs between members of two composites.

    A composite is one column wide, so a pair reaches the next composite at most.
    """
    members = _members_by_type(specs)
    pairs: dict[tuple[str, str, int, int], dict[tuple[str, str], None]] = defaultdict(
        dict
    )
    for conn in tileconn:
        for a_name, a_index, a in members[conn.a]:
            for b_name, b_index, b in members[conn.b]:
                dx = a.dx + conn.dx - b.dx
                dy = a.dy + conn.dy - b.dy
                if a_name == b_name and dx == 0 and dy == 0:
                    continue
                step = (dx > 0) - (dx < 0)
                pairs[a_name, b_name, step, dy].update(
                    dict.fromkeys(
                        (f"M{a_index}_{wire_a}", f"M{b_index}_{wire_b}")
                        for wire_a, wire_b in conn.wire_pairs
                    )
                )
    return [
        TileConnection(*key, list(wires))
        for key, wires in sorted(pairs.items())
        if wires
    ]
