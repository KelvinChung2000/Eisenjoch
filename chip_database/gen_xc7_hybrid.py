"""Generate a hybrid chipdb: real XC7 tiles, wires and PIPs from prjxray with synthetic BELs."""

import argparse
import hashlib
import re
import subprocess
import time
from collections import Counter, defaultdict
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING

from himbaechel_dbgen.chip import Chip, ClockEdge, TimingValue

from chip_database import UPSTREAM
from chip_database.gen_xc7_columns import (
    Composite,
    CompositeSpec,
    composite_tileconn,
    create_composite,
)
from chip_database.prjxray import (
    BRAM_TYPES,
    CLB_TYPES,
    DSP_TYPES,
    INT_TYPES,
    PipStats,
    TileConnection,
    load_tile_type,
    load_tileconn,
    load_tilegrid,
)
from chip_database.tile_parts import (
    create_null_tile,
    open_chip,
    set_pip_timing,
    write_chip,
)
from chip_database.xc7_cell_timing import (
    BEL_ARCS,
    SPEED_GRADE,
    ClockToQArc,
    CombArc,
    Corners,
    SetupHoldArc,
    cell_timing,
)
from chip_database.xc7_nodes import (
    Grid,
    WireSets,
    add_nodes,
    bridge_clock_columns,
    join_through_tiles,
)
from chip_database.xc7_sites import NOTIONAL_BUFFERS
from chip_database.xc7_tiles import (
    RELAY_LANES,
    RELAY_MESHES,
    TileContents,
    create_bufg_tile,
    create_io_tile,
    create_xray_tile,
    relay_wires,
)

if TYPE_CHECKING:
    from collections.abc import Iterable, Sequence

BBASM = UPSTREAM / "build/bba/bbasm"
CHIPDB_DIR = Path(__file__).parent

IO_TILES = ("IO_L", "IO_R", "IOB_W", "IOB_E")
IO_TILE_OF = {
    "LIOB33": "IO_L",
    "LIOB33_SING": "IO_L",
    "RIOB33": "IO_R",
    "RIOB33_SING": "IO_R",
}
"""The IO tile that stands for a prjxray one."""

HEADLINE_BELS = (
    "LUT6",
    "DFF",
    "DSP48E1",
    "RAMB18E1",
    "RAMB36E1",
    "FIFO18E1",
    "FIFO36E1",
)
"""The BEL types that the capacity line always names."""

PIP_DELAYS_PS = {
    **{f"SPAN{tiles}": 10 * tiles for tiles in (1, 2, 4, 6, 12, 18)},
    "SPAN": 10,
    "DELIVER": 50,
    "MUX": 150,
    "SWINPUT": 50,
    "TILE_ROUTING": 10,
    "PSEUDO": 30,
    "PASS": 200,
}
"""A span costs 10 ps a tile, so that an A* bound of 10 ps a tile is admissible."""

LONG_WIRE = re.compile(r"(?:M[^_]*_)?(?:CLBLL_|CLBLM_|INT_INTERFACE_|BRAM_)?L[HV]")


@dataclass(frozen=True, kw_only=True)
class Fabric:
    """The tiles to generate, and the composites that some of them hold."""

    name: str
    device: str
    grid: Grid
    tileconn: Sequence[TileConnection]
    composites: Sequence[CompositeSpec] = ()
    include_bufg: bool = False


def parse_size(text: str) -> tuple[int, int]:
    width, _, height = text.lower().partition("x")
    return int(width), int(height or width)


def _create_tiles(
    chip: Chip, xray: Path, fabric: Fabric, tileconn_wires: dict[str, set[str]]
) -> tuple[dict[str, TileContents], list[Composite]]:
    tiles = {name: create_io_tile(chip, xray, name) for name in IO_TILES}
    create_null_tile(chip)
    composites = []
    specs = {spec.name: spec for spec in fabric.composites}
    synthetic = sorted((*specs, "CLK_BUFG")) if specs else []
    for name in synthetic:
        if name == "CLK_BUFG":
            tiles[name] = create_bufg_tile(chip)
        else:
            composites.append(
                create_composite(chip, xray, specs[name], fabric.tileconn)
            )
            tiles[name] = composites[-1].contents
    real = sorted(
        set(fabric.grid.types.values())
        - {"NULL", "IOB", "IOB_W", "IOB_E"}
        - IO_TILE_OF.keys()
        - set(synthetic)
    )
    for name in real:
        tiles[name] = create_xray_tile(
            chip,
            xray,
            name,
            tileconn_wires=tileconn_wires.get(name, set()),
            include_bufg=fabric.include_bufg,
        )
    print(
        f"Created {len(real)} tile types from prjxray"
        f" and {len(synthetic)} synthetic tile types"
    )
    return tiles, composites


def _place_tiles(
    chip: Chip, grid: Grid, tiles: dict[str, TileContents]
) -> Counter[str]:
    placed: Counter[str] = Counter()
    for y in range(grid.height):
        for x in range(grid.width):
            real = grid.types.get((x, y), "NULL")
            name = IO_TILE_OF.get(real, real)
            if name not in tiles:
                name = "NULL"
            chip.set_tile_type(x, y, name)
            placed[name] += 1
    return placed


def _print_capacity(
    placed: Counter[str], tiles: dict[str, TileContents], *, include_bufg: bool
) -> None:
    n_int = sum(placed[t] for t in INT_TYPES)
    n_clb = sum(placed[t] for t in CLB_TYPES | {"CLB"})
    n_io = sum(placed[t] for t in IO_TILES)
    n_null = placed["NULL"]
    n_routing = placed.total() - n_int - n_clb - n_io - n_null
    print(
        f"Tile assignment: {n_int} INT, {n_clb} CLB, {n_io} IO, {n_routing} routing, {n_null} NULL"
    )
    capacity: Counter[str] = Counter()
    for name, count in placed.items():
        for bel_type, bels in tiles[name].bels.items() if name in tiles else ():
            capacity[bel_type] += bels * count
    headline = (*HEADLINE_BELS, "BUFG") if include_bufg else HEADLINE_BELS
    others = sorted(capacity.keys() - {*HEADLINE_BELS, "BUFG", "DLATCH"})
    print(
        "Capacity: "
        + ", ".join(f"~{capacity[bel]} {bel}s" for bel in (*headline, *others))
    )


def _node_wires(
    xray: Path,
    fabric: Fabric,
    tiles: dict[str, TileContents],
    tileconn_wires: dict[str, set[str]],
) -> dict[str, set[str]]:
    """Return the wires that nodes join, by tile type.

    With BUFG, every tile type counts, so that the clock tiles follow tileconn. Without it, only
    the INT, CLB, BRAM and DSP tiles do.
    """
    composites = {spec.name for spec in fabric.composites}
    if fabric.include_bufg:
        return {
            name: set(t.wires) for name, t in tiles.items() if name not in composites
        }
    wires = {t: tileconn_wires[t] for t in BRAM_TYPES | DSP_TYPES if t in tiles}
    for name in INT_TYPES | CLB_TYPES:
        if name in tiles:
            data = load_tile_type(xray, name)
            real = set(data["wires"].keys()) if data else set()
            wires[name] = real | tileconn_wires[name]
    return wires


def _relay_tileconn() -> list[TileConnection]:
    """Join the relay wires of tiles that touch, so that a clock crosses the fabric in PIPs."""
    lanes = [
        relay_wires(mesh, lane) for mesh in RELAY_MESHES for lane in range(RELAY_LANES)
    ]
    across = [(lane["E"], lane["W"]) for lane in lanes]
    down = [(lane["S"], lane["N"]) for lane in lanes]
    types = ("CLB", "BRAM", "DSP", "IOB_W", "IOB_E", "CLK_BUFG")
    return [
        conn
        for a in types
        for b in types
        for conn in (
            TileConnection(a, b, 1, 0, across),
            TileConnection(a, b, 0, 1, down),
        )
    ]


def _io_tileconn(
    composites: Iterable[Composite], tileconn: Iterable[TileConnection]
) -> list[TileConnection]:
    """Join the IO interface wires of an IOB tile to the INT members of the composite beside it."""
    interface_pairs = {}
    for conn in tileconn:
        interface_pairs[conn.a, conn.b] = conn.wire_pairs
        interface_pairs[conn.b, conn.a] = [(b, a) for a, b in conn.wire_pairs]
    conns = []
    for composite in composites:
        for member, wires in zip(
            composite.spec.members, composite.member_wires, strict=True
        ):
            if member.tile_type not in INT_TYPES:
                continue
            side = member.tile_type.removeprefix("INT_")
            iob, dx = ("IOB_W", 1) if side == "L" else ("IOB_E", -1)
            pairs = [
                (interface, wires[wire])
                for interface, wire in interface_pairs.get(
                    (f"IO_INT_INTERFACE_{side}", member.tile_type), ()
                )
                if wire in wires
            ]
            if pairs:
                conns.append(TileConnection(iob, composite.spec.name, dx, 0, pairs))
    print(
        f"Added {len(conns)} IOB_{{W,E}}↔composite tileconn "
        f"entries ({sum(len(conn.wire_pairs) for conn in conns)} wire pairs) from real "
        f"IO_INT_INTERFACE_{{L,R}}↔INT_{{L,R}} pairs"
    )
    return conns


def _join_long_wires(
    sets: WireSets,
    used: set[tuple[int, int, str]],
    grid: Grid,
    composites: Iterable[Composite],
    tileconn: Iterable[TileConnection],
) -> None:
    """Make the LH and LV wires inside a composite one node.

    A PIP already joins each internal pair. Short wires stay that way, because joining them
    makes millions of small nodes and few of their routing shapes are the same.
    """
    pair_count = union_count = 0
    for composite in composites:
        for (real_a, real_b), (a, b) in composite.internal_pairs(tileconn):
            if not (LONG_WIRE.match(real_a) and LONG_WIRE.match(real_b)):
                continue
            for x, y in grid.places[composite.spec.name]:
                if (x, y, a) in used or (x, y, b) in used:
                    continue
                pair_count += 1
                union_count += sets.join_new((x, y, a), (x, y, b))
    print(
        f"Intra-composite long-wire unifications: "
        f"{union_count} unions from {pair_count} pairs"
    )


def _join_neighbours(
    sets: WireSets,
    used: set[tuple[int, int, str]],
    grid: Grid,
    tiles: dict[str, TileContents],
    tileconn: Iterable[TileConnection],
) -> None:
    pair_count = union_count = overlap_count = 0
    for conn in tileconn:
        if conn.a not in tiles or conn.b not in tiles:
            continue
        pairs = [
            (a, b)
            for a, b in conn.wire_pairs
            if a in tiles[conn.a].wires and b in tiles[conn.b].wires
        ]
        for x, y in grid.places[conn.a]:
            if grid.type_at(x + conn.dx, y + conn.dy) != conn.b:
                continue
            for wire_a, wire_b in pairs:
                a, b = (x, y, wire_a), (x + conn.dx, y + conn.dy, wire_b)
                if a in used or b in used:
                    overlap_count += 1
                    continue
                pair_count += 1
                union_count += sets.join_new(a, b)
    nodes = sets.nodes()
    print(
        f"Created {len(nodes)} synthetic inter-tile routing nodes "
        f"from {pair_count} tileconn pairs "
        f"({sum(map(len, nodes))} wires, {union_count} unions, "
        f"{overlap_count} pre-owned pairs skipped)"
    )


def _timing_value(corners: Corners) -> TimingValue:
    """Copy each corner. The constructor of `TimingValue` replaces a corner of 0 ps."""
    value = TimingValue()
    value.fast_min, value.fast_max = corners.fast_min, corners.fast_max
    value.slow_min, value.slow_max = corners.slow_min, corners.slow_max
    return value


def _bel_pins(chip: Chip, bel_types: set[str]) -> dict[str, set[str]]:
    names = {index: name for name, index in chip.strs.strs.items()}
    pins: dict[str, set[str]] = {}
    for tile_type in chip.tile_types:
        for bel in tile_type.bels:
            bel_type = names[bel.bel_type.index]
            if bel_type not in bel_types:
                continue
            bel_pins = {names[pin.name.index] for pin in bel.pins}
            if pins.setdefault(bel_type, bel_pins) != bel_pins:
                raise RuntimeError(
                    f"BEL {bel_type} has pin sets {sorted(pins[bel_type])} and {sorted(bel_pins)}"
                )
    if pins.keys() != bel_types:
        raise RuntimeError(
            f"BEL types {sorted(bel_types - pins.keys())} have no BEL in any tile"
        )
    return pins


def _set_timing(chip: Chip, xray: Path, bel_types: set[str]) -> None:
    set_pip_timing(
        chip,
        {name: (delay, 5000, 1000) for name, delay in PIP_DELAYS_PS.items()},
        speed_grade=SPEED_GRADE,
    )
    sdf_arcs = cell_timing(
        timings_dir=xray / "timings",
        bel_pins=_bel_pins(chip, bel_types=bel_types & BEL_ARCS.keys()),
    )
    for bel_type in sorted(bel_types):
        variant = chip.timing.add_cell_variant(SPEED_GRADE, bel_type)
        if bel_type in NOTIONAL_BUFFERS:
            variant.add_comb_arc("I", "O", TimingValue(100))
        for arc in sdf_arcs.get(bel_type, ()):
            match arc:
                case CombArc(source, sink, delay):
                    variant.add_comb_arc(source, sink, _timing_value(delay))
                case ClockToQArc(clock, output, delay):
                    variant.add_clock_out(
                        clock, output, ClockEdge.RISING, _timing_value(delay)
                    )
                case SetupHoldArc(clock, data, setup, hold):
                    variant.add_setup_hold(
                        clock,
                        data,
                        ClockEdge.RISING,
                        _timing_value(setup),
                        _timing_value(hold),
                    )


def generate_xc7_hybrid(output: Path, xray: Path, fabric: Fabric) -> None:
    """Write the chipdb of *fabric* to *output* as BBA."""
    grid = fabric.grid
    print(f"Grid: {grid.width}x{grid.height}")
    chip = open_chip(fabric.name, fabric.device, width=grid.width, height=grid.height)
    between_composites = composite_tileconn(fabric.composites, fabric.tileconn)
    tileconn_wires: dict[str, set[str]] = defaultdict(set)
    for conn in (*fabric.tileconn, *between_composites):
        for a, b in conn.wire_pairs:
            tileconn_wires[conn.a].add(a)
            tileconn_wires[conn.b].add(b)

    tiles, composites = _create_tiles(chip, xray, fabric, tileconn_wires)
    placed = _place_tiles(chip, grid, tiles)
    _print_capacity(placed, tiles, include_bufg=fabric.include_bufg)

    print("Creating inter-tile routing nodes from tileconn...")
    wires = _node_wires(xray, fabric, tiles, tileconn_wires)
    sets = join_through_tiles(grid, fabric.tileconn, wires)
    print(f"Bridged {bridge_clock_columns(grid, sets, wires)} wires across CMT gaps")
    nodes = sets.nodes()
    add_nodes(chip, nodes)
    print(f"Created {len(nodes)} inter-tile routing nodes")

    stats = PipStats()
    for tile in tiles.values():
        stats += tile.pip_stats
    print(
        f"prjxray PIPs: total={stats.total} bidi_reversed={stats.bidi} "
        f"pseudo={stats.pseudo} pass_tx={stats.pass_transistor}"
    )
    classes = ", ".join(f"{name}={n}" for name, n in sorted(stats.by_class.items()))
    print(f"prjxray PIP timing classes: {classes}")

    synthetic_tileconn = (
        *between_composites,
        *_relay_tileconn(),
        *_io_tileconn(composites, fabric.tileconn),
    )
    print("Creating synthetic inter-tile routing components...")
    used = {wire for node in nodes for wire in node}
    synthetic = WireSets()
    _join_long_wires(synthetic, used, grid, composites, fabric.tileconn)
    _join_neighbours(synthetic, used, grid, tiles, synthetic_tileconn)
    add_nodes(
        chip, (sorted(n, key=lambda w: (w[1], w[0], w[2])) for n in synthetic.nodes())
    )

    _set_timing(chip, xray, {bel for tile in tiles.values() for bel in tile.bels})
    write_chip(chip, str(output))
    print(f"Wrote {output}")


def _input_hash(tilegrid: Path, tileconn: Path, size: str | None) -> str:
    """Return the SHA-256 of the generators, the device files and the grid size."""
    digest = hashlib.sha256()
    for file in (*sorted(CHIPDB_DIR.glob("*.py")), tilegrid, tileconn):
        digest.update(file.read_bytes())
    digest.update((size or "full").encode())
    return digest.hexdigest()


def assemble(bba: Path) -> Path:
    """Assemble *bba* with nextpnr's bbasm and return the .bin beside it."""
    output = bba.with_suffix(".bin")
    subprocess.run([BBASM, "--le", bba, output], check=True)
    return output


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Generate hybrid chipdb: real XC7 tiles + synthetic LUT6/DFF BELs"
    )
    parser.add_argument(
        "output",
        nargs="?",
        type=Path,
        default=CHIPDB_DIR / "xc7_hybrid.bin",
        help="Output .bin file path (default: chip_database/xc7_hybrid.bin)",
    )
    for name in ("tilegrid", "tileconn"):
        parser.add_argument(
            f"--{name}", type=Path, required=True, help=f"Path to {name}.json"
        )
    parser.add_argument(
        "--xray", type=Path, required=True, help="Path to prjxray-db/artix7"
    )
    parser.add_argument(
        "--size",
        default=None,
        help="Override grid size NxN (default: use tilegrid dimensions)",
    )
    parser.add_argument(
        "--force", action="store_true", help="Force regeneration even if cached"
    )
    args = parser.parse_args()

    output = args.output.with_suffix(".bin")
    cached_hash = output.with_name(f"{output.name}.hash")
    inputs = _input_hash(args.tilegrid, args.tileconn, args.size)
    if (
        not args.force
        and output.exists()
        and cached_hash.exists()
        and cached_hash.read_text().strip() == inputs
    ):
        size_mb = output.stat().st_size / (1024 * 1024)
        print(f"Using cached XC7 hybrid chipdb: {output} ({size_mb:.1f} MB)")
        return

    print("Generating XC7 hybrid chipdb (this is cached for future runs)...")
    start = time.time()
    bba = output.with_suffix(".bba")
    size = parse_size(args.size) if args.size else None
    fabric = Fabric(
        name="xc7_hybrid",
        device="XC7A50T",
        grid=Grid.of(load_tilegrid(args.tilegrid), size),
        tileconn=load_tileconn(args.tileconn),
    )
    generate_xc7_hybrid(bba, args.xray, fabric)
    print("Assembling binary...")
    assemble(bba)
    bba.unlink()
    cached_hash.write_text(f"{inputs}\n")
    size_mb = output.stat().st_size / (1024 * 1024)
    print(f"XC7 hybrid chipdb: {size_mb:.1f} MB ({time.time() - start:.1f}s)")


if __name__ == "__main__":
    main()
