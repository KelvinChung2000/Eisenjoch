"""The routing nodes that join the wires of neighbouring xc7 tiles."""

from collections import defaultdict
from dataclasses import dataclass
from functools import cached_property
from typing import TYPE_CHECKING, Self

from himbaechel_dbgen.chip import Chip, NodeWire

from chip_database.prjxray import CLB_TYPES, INT_TYPES, TileConnection, TileGrid

if TYPE_CHECKING:
    from collections.abc import Collection, Iterable, Mapping

type WireAt = tuple[int, int, str]


@dataclass(frozen=True)
class Grid:
    """The tile type at each place. A tile outside *width* and *height* is cut off."""

    width: int
    height: int
    types: Mapping[tuple[int, int], str]

    @classmethod
    def of(cls, tilegrid: TileGrid, size: tuple[int, int] | None = None) -> Self:
        types = {(t["grid_x"], t["grid_y"]): t["type"] for t in tilegrid.values()}
        if size is None:
            size = (max(x for x, _ in types) + 1, max(y for _, y in types) + 1)
        return cls(*size, types)

    def contains(self, x: int, y: int) -> bool:
        return 0 <= x < self.width and 0 <= y < self.height

    def type_at(self, x: int, y: int) -> str | None:
        return self.types.get((x, y)) if self.contains(x, y) else None

    @cached_property
    def places(self) -> Mapping[str, list[tuple[int, int]]]:
        """The places of each tile type."""
        places = defaultdict(list)
        for (x, y), tile_type in self.types.items():
            if self.contains(x, y):
                places[tile_type].append((x, y))
        return places


class WireSets:
    """Disjoint sets of wires. Each set of two or more wires becomes one node."""

    def __init__(self) -> None:
        self._parent: dict[WireAt, WireAt] = {}

    def __contains__(self, wire: WireAt) -> bool:
        return wire in self._parent

    def add(self, wire: WireAt) -> None:
        self._parent.setdefault(wire, wire)

    def _find(self, wire: WireAt) -> WireAt:
        parent = self._parent
        while parent[wire] != wire:
            parent[wire] = parent[parent[wire]]
            wire = parent[wire]
        return wire

    def join(self, a: WireAt, b: WireAt) -> bool:
        """Merge the sets of two wires and return whether they were apart."""
        root_a, root_b = self._find(a), self._find(b)
        self._parent[root_a] = root_b
        return root_a != root_b

    def join_new(self, a: WireAt, b: WireAt) -> bool:
        """Add two wires if they are new, then merge their sets."""
        self.add(a)
        self.add(b)
        return self.join(a, b)

    def nodes(self) -> list[list[WireAt]]:
        sets = defaultdict(list)
        for wire in self._parent:
            sets[self._find(wire)].append(wire)
        return [wires for wires in sets.values() if len(wires) > 1]


def add_nodes(chip: Chip, nodes: Iterable[list[WireAt]]) -> None:
    for wires in nodes:
        chip.add_node([NodeWire(x, y, wire) for x, y, wire in wires])


def join_through_tiles(
    grid: Grid,
    tileconn: Iterable[TileConnection],
    wires_of: Mapping[str, Collection[str]],
) -> WireSets:
    """Join the wires of the tile types in *wires_of* that tileconn connects.

    A connection can go through tiles of other types, such as VBRK and INT_FEEDTHRU.
    """
    neighbours = defaultdict(list)
    for conn in tileconn:
        for a, b in conn.wire_pairs:
            neighbours[conn.a, a].append((conn.b, b, conn.dx, conn.dy))
            neighbours[conn.b, b].append((conn.a, a, -conn.dx, -conn.dy))

    sets = WireSets()
    starts = [
        (x, y, tile_type, wire)
        for tile_type in sorted(wires_of)
        for x, y in grid.places[tile_type]
        for wire in wires_of[tile_type]
    ]
    for x, y, _, wire in starts:
        sets.add((x, y, wire))

    reached: set[WireAt] = set()
    for start_x, start_y, start_type, start_wire in starts:
        start = (start_x, start_y, start_wire)
        if start in reached:
            continue
        reached.add(start)
        visited = {start}
        frontier = [(start_x, start_y, start_type, start_wire)]
        while frontier:
            x, y, tile_type, wire = frontier.pop()
            for next_type, next_wire, dx, dy in neighbours[tile_type, wire]:
                place = (x + dx, y + dy, next_wire)
                if place in visited or grid.type_at(x + dx, y + dy) != next_type:
                    continue
                visited.add(place)
                if place in sets:
                    sets.join(start, place)
                    reached.add(place)
                frontier.append((x + dx, y + dy, next_type, next_wire))
    return sets


def bridge_clock_columns(
    grid: Grid, sets: WireSets, wires_of: Mapping[str, Collection[str]]
) -> int:
    """Join each INT tile that has no CLB beside it to the nearest INT tile that has one.

    The NULL columns of the clock management tiles cut the INT tiles on the IO side off the
    fabric. Return the number of joined wires.
    """
    beside_clb = {
        x + dx
        for (x, y), tile_type in grid.types.items()
        if tile_type in CLB_TYPES | {"CLB"}
        for dx in (-1, 1)
        if grid.types.get((x + dx, y)) in INT_TYPES
    }
    bridged = 0
    for y in range(grid.height):
        for x in range(grid.width):
            tile_type = grid.type_at(x, y)
            if tile_type not in INT_TYPES or x in beside_clb:
                continue
            columns = [c for c in sorted(beside_clb) if grid.type_at(c, y) == tile_type]
            if not columns:
                continue
            nearest = min(columns, key=lambda column: abs(column - x))
            for wire in wires_of.get(tile_type, ()):
                if (x, y, wire) in sets and (nearest, y, wire) in sets:
                    sets.join((x, y, wire), (nearest, y, wire))
                    bridged += 1
    return bridged
