"""The Project X-Ray files that describe the tiles of an xc7 device."""

import json
import re
from collections import Counter
from dataclasses import dataclass, field
from functools import cache
from typing import TYPE_CHECKING, Self, TypedDict

if TYPE_CHECKING:
    from collections.abc import Callable, Collection, Iterable
    from pathlib import Path

    from himbaechel_dbgen.chip import TileType

CLB_TYPES = frozenset({"CLBLL_L", "CLBLL_R", "CLBLM_L", "CLBLM_R"})
INT_TYPES = frozenset({"INT_L", "INT_R"})
BRAM_TYPES = frozenset({"BRAM_L", "BRAM_R"})
DSP_TYPES = frozenset({"DSP_L", "DSP_R"})


class XrayPin(TypedDict):
    wire: str


class XraySite(TypedDict):
    name: str
    type: str
    site_pins: dict[str, XrayPin | None]


class XrayPip(TypedDict):
    src_wire: str
    dst_wire: str
    is_pseudo: str | int
    is_pass_transistor: str | int
    is_directional: str | int


class XrayTileType(TypedDict):
    wires: dict[str, object]
    pips: dict[str, XrayPip]
    sites: list[XraySite]


class GridTile(TypedDict):
    grid_x: int
    grid_y: int
    type: str


type TileGrid = dict[str, GridTile]


@dataclass(frozen=True, slots=True)
class TileConnection:
    """Wires that are one node wherever tile type *b* is at (*dx*, *dy*) from type *a*."""

    a: str
    b: str
    dx: int
    dy: int
    wire_pairs: list[tuple[str, str]]


def load_tilegrid(tilegrid: Path) -> TileGrid:
    return json.loads(tilegrid.read_text())


def load_tileconn(tileconn: Path) -> list[TileConnection]:
    return [
        TileConnection(
            *entry["tile_types"],
            *entry["grid_deltas"],
            [(a, b) for a, b in entry["wire_pairs"]],
        )
        for entry in json.loads(tileconn.read_text())
    ]


@cache
def load_tile_type(xray: Path, name: str) -> XrayTileType | None:
    """Return the tile type, or `None` if the database has no file for it."""
    file = xray / f"tile_type_{name}.json"
    return json.loads(file.read_text()) if file.exists() else None


def require_tile_type(xray: Path, name: str) -> XrayTileType:
    data = load_tile_type(xray, name)
    if data is None:
        raise RuntimeError(
            f"{xray} has no tile_type_{name}.json. Use a complete database."
        )
    return data


@dataclass
class PipStats:
    total: int = 0
    bidi: int = 0
    pseudo: int = 0
    pass_transistor: int = 0
    by_class: Counter[str] = field(default_factory=Counter)

    def __iadd__(self, other: Self) -> Self:
        self.total += other.total
        self.bidi += other.bidi
        self.pseudo += other.pseudo
        self.pass_transistor += other.pass_transistor
        self.by_class.update(other.by_class)
        return self


def add_xray_pips(
    tt: TileType,
    data: XrayTileType,
    *,
    classify: Callable[[str], str],
    rename: Callable[[str], str] = str,
) -> PipStats:
    """Create the PIPs of *data*. *classify* gives the timing class of a plain PIP."""
    stats = PipStats()
    for pip in data["pips"].values():
        src, dst = rename(pip["src_wire"]), rename(pip["dst_wire"])
        pseudo = bool(int(pip["is_pseudo"]))
        pass_transistor = bool(int(pip["is_pass_transistor"]))
        bidirectional = not int(pip["is_directional"])
        if pass_transistor:
            timing_class = "PASS"
        elif pseudo:
            timing_class = "PSEUDO"
        else:
            timing_class = classify(pip["dst_wire"])
        tt.create_pip(src, dst, timing_class=timing_class)
        if bidirectional:
            tt.create_pip(dst, src, timing_class=timing_class)
        stats.total += 1
        stats.bidi += bidirectional
        stats.pseudo += pseudo
        stats.pass_transistor += pass_transistor
        stats.by_class[timing_class] += 1
    return stats


_SPAN_WIRE = re.compile(
    r"(?:EE|WW|NN|SS|NE|NW|SE|SW|EL|ER|NL|NR|SL|SR|WL|WR)(?P<tiles>\d+)"
)


def _span_length(wire: str) -> int | None:
    """Return the length in tiles of a routing span, or `None` for another wire."""
    if wire.startswith("LV"):
        return 18
    if wire.startswith("LH"):
        return 12
    match = _SPAN_WIRE.match(wire)
    tiles = int(match["tiles"]) if match else None
    return tiles if tiles in (1, 2, 4, 6) else None


def routing_class(dst_wire: str) -> str:
    """Return the timing class of a PIP: cheap on spans, dear inside switch matrices."""
    span = _span_length(dst_wire)
    if span is not None:
        return f"SPAN{span}"
    if any(part in dst_wire for part in ("IMUX", "LOGIC_OUTS", "BYP", "CLK")):
        return "DELIVER"
    return "MUX"


def wire_type(wire: str) -> str:
    """Return the coarse nextpnr wire class of a prjxray wire."""
    upper = wire.upper()
    for clock in ("BUFG", "GCLK", "HCLK"):
        if clock in upper:
            return clock
    return "CLK" if "CLK" in upper and "LOGIC" not in upper else "ROUTING"


def sites_of(data: XrayTileType, types: Collection[str]) -> Iterable[XraySite]:
    return (site for site in data["sites"] if site["type"] in types)
