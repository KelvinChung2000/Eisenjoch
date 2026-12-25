"""Run VTR benchmarks through Yosys and the Eisenjoch pack, place, route and timing flow.

Usage: uv run python benchmark/drivers/run_benchmarks.py [--size NxN] [--benchmarks name1,name2]
"""

import json
import math
import os
import subprocess
import sys
import time
from collections import Counter
from itertools import chain
from pathlib import Path
from typing import Annotated, Any, Literal, Required, TypedDict

import typer
from eisenjoch import Context, PlaceOptions, Placer
from io_placement import io_cells, is_clock, lock_all_ios

ROOT = Path(__file__).resolve().parents[2]
VERILOG_DIR = ROOT / "benchmark/verilog"
OUTPUT_DIR = ROOT / "benchmark/output"
DEMO_DIR = ROOT / "demo"
UPSTREAM = Path(os.environ.get("EISENJOCH_UPSTREAM") or ROOT / "third_party/nextpnr")
BBASM = UPSTREAM / "build/bba/bbasm"
RAM_PRIMITIVES = VERILOG_DIR / "ram_primitives.v"

NEEDS_RAM = {"ch_intrinsics", "mkPktMerge", "or1200", "LU8PEEng", "spree", "raygentop"}

TOP_MODULES = {
    "diffeq1": "diffeq_paj_convert",
    "diffeq2": "diffeq_f_systemC",
    "ch_intrinsics": "memset",
    "sha": "sha1",
    "stereovision0": "sv_chip0_hierarchy_no_mem",
    "stereovision1": "sv_chip1_hierarchy_no_mem",
    "stereovision2": "sv_chip2_hierarchy_no_mem",
    "stereovision3": "sv_chip3_hierarchy_no_mem",
    "blob_merge": "RLE_BlobMerging",
    "bgm": "bgm",
    "mkPktMerge": "mkPktMerge",
    "raygentop": "paj_raygentop_hierarchy_no_mem",
    "or1200": "or1200_flat",
    "LU8PEEng": "LU8PEEng",
    "spree": "system",
}

SLICES_PER_TILE = 8
NON_BRAM_ROW_FRACTION = 14.0 / 15.0
EDGE_IOS_PER_UNIT_SIDE = 8.0
UNROUTABLE_DENSITY = 0.70
LUT_HEADROOM = 2.0
MIN_GRID_SIDE = 30


class BenchmarkResult(TypedDict, total=False):
    """One entry of results.json. Each stage of the flow adds its keys when it ends."""

    status: Required[str]
    error: str
    skip_reason: str
    luts: int
    dffs: int
    ios: int
    cell_types: dict[str, int]
    synth_time: float
    grid_size: str
    cells: int
    nets: int
    load_time: float
    pack_time: float
    place_time: float
    route_time: float
    timing_time: float
    total_time: float
    max_density_pct: float
    avg_density_pct: float
    density_hotspot: tuple[int, int]
    fmax_mhz: float | None
    wns_ns: float | None
    tns_ns: float
    failing_endpoints: int
    total_endpoints: int


class Stopwatch:
    """`lap` returns the seconds since the previous lap."""

    def __init__(self) -> None:
        self._last = time.perf_counter()

    def lap(self) -> float:
        last, self._last = self._last, time.perf_counter()
        return self._last - last


def grid_side(logic_cells: int, *, ios: int) -> int:
    """Smallest side, rounded up to 10, that fits the logic with headroom and the edge IOs."""
    target = int(logic_cells * LUT_HEADROOM)
    inner_tiles = target / (NON_BRAM_ROW_FRACTION * SLICES_PER_TILE)
    logic_side = math.ceil(math.sqrt(inner_tiles)) + 2
    io_side = math.ceil(ios / EDGE_IOS_PER_UNIT_SIDE) + 2 if ios > 0 else 0
    return max((max(logic_side, io_side) + 9) // 10 * 10, MIN_GRID_SIDE)


def side_of(size: str) -> int:
    """Side N of a grid size written as NxN."""
    return int(size.lower().split("x")[0])


def run_tool(command: list[str | Path], *, cwd: Path = ROOT) -> str:
    result = subprocess.run(
        command, cwd=cwd, capture_output=True, check=False, text=True
    )
    if result.returncode != 0:
        raise RuntimeError(result.stderr)
    return result.stdout


def generate_chipdb(size: str, chipdb: Path) -> None:
    print(f"  Generating {size} chipdb...")
    clock = Stopwatch()
    bba = chipdb.with_suffix(".bba").resolve()
    generator = [sys.executable, "-m", "chip_database.gen_chipdb", bba, "--size", size]
    print(f"  {run_tool(generator).strip()}")
    print("  Assembling binary...")
    run_tool([BBASM, "--le", bba, chipdb.resolve()])
    bba.unlink()
    print(f"  Chipdb: {megabytes(chipdb)} ({clock.lap():.1f}s)")


def megabytes(path: Path) -> str:
    return f"{path.stat().st_size / (1024 * 1024):.1f} MB"


def get_or_create_chipdb(side: int, out_dir: Path) -> Path:
    size = f"{side}x{side}"
    chipdb = out_dir / f"benchmark_{size}.bin"
    if chipdb.exists():
        print(f"  Using cached {size} chipdb: {megabytes(chipdb)}")
    else:
        generate_chipdb(size, chipdb)
    return chipdb


def synthesize(name: str, output_json: Path) -> BenchmarkResult:
    clock = Stopwatch()
    top = TOP_MODULES.get(name, name)
    ram_read = f"read_verilog -defer {RAM_PRIMITIVES}\n" if name in NEEDS_RAM else ""
    script = f"""
read_verilog -defer {VERILOG_DIR / name}.v
{ram_read}hierarchy -top {top} -check
synth -top {top} -flatten -noalumacc
async2sync
dfflegalize -cell $_DFF_P_ 01 -cell $_DLATCH_P_ 01
dfflibmap -liberty {DEMO_DIR / "cells.lib"}
techmap -map +/adff2dff.v
abc -lut 6
techmap -map {DEMO_DIR / "cells_map.v"}
clean -purge
opt_clean
delete t:$scopeinfo
clean -purge
write_json {output_json}
"""
    run_tool(["yosys", "-q", "-p", script])

    design = json.loads(output_json.read_text())
    if not design["modules"]:
        raise RuntimeError(f"{output_json} has no modules. Check the top module {top}.")
    module = next(iter(design["modules"].values()))
    insert_clock_bufgs(module)
    output_json.write_text(json.dumps(design, indent=2) + "\n")

    cell_types = Counter(cell["type"] for cell in module["cells"].values())
    return BenchmarkResult(
        status="synth_ok",
        luts=cell_types["LUT6"],
        dffs=cell_types["DFF"],
        ios=sum(len(port["bits"]) for port in module["ports"].values()),
        cell_types=dict(cell_types),
        synth_time=clock.lap(),
    )


def insert_clock_bufgs(module: dict[str, Any]) -> None:
    """Put a BUFG on each clock port that drives a DFF.

    yosys clkbufmap cannot see the clock pin of the synthetic DFF.
    """
    cells, ports, netnames = module["cells"], module["ports"], module["netnames"]
    groups = chain(
        (port["bits"] for port in ports.values()),
        (net["bits"] for net in netnames.values()),
        *(cell["connections"].values() for cell in cells.values()),
    )
    used = (bit for bits in groups for bit in bits if isinstance(bit, int))
    next_bit = max(used, default=0) + 1
    clock_ports = sorted(
        (port["bits"][0], name)
        for name, port in ports.items()
        if port["direction"] == "input"
        and is_clock(name)
        and len(port["bits"]) == 1
        and isinstance(port["bits"][0], int)
    )
    for clock_bit, name in clock_ports:
        loads = [
            cell["connections"]
            for cell in cells.values()
            if cell["type"] == "DFF" and cell["connections"]["CLK"] == [clock_bit]
        ]
        if not loads:
            continue
        for connections in loads:
            connections["CLK"] = [next_bit]
        attributes = {"src": "clkbufmap"}
        cells[f"$bufg${name}"] = {
            "hide_name": 1,
            "type": "BUFG",
            "parameters": {},
            "attributes": attributes,
            "port_directions": {"I": "input", "O": "output"},
            "connections": {"I": [clock_bit], "O": [next_bit]},
        }
        netnames[f"$bufg${name}$O"] = {
            "hide_name": 1,
            "bits": [next_bit],
            "attributes": attributes,
        }
        next_bit += 1


def progress(text: str) -> None:
    print(text, end=" ", flush=True)


def report_locked_ios(ctx: Context) -> None:
    left_over = lock_all_ios(ctx)
    ios = io_cells(ctx)
    if left_over:
        print(
            f"    WARNING: {len(left_over)} IO cells failed to pre-place (of {len(ios)} total)"
        )
    elif ios:
        progress(f"    Pre-placed {len(ios)}/{len(ios)} IO cells")


def is_routable(ctx: Context, result: BenchmarkResult) -> bool:
    """Record the density of the placement and compare its densest window with the limit."""
    density = ctx.placement_density(window=10)
    peak, average = density["max_density"], density["avg_density"]
    x, y = density["hotspot"]
    result["max_density_pct"] = peak * 100
    result["avg_density_pct"] = average * 100
    result["density_hotspot"] = (x, y)

    used = " ".join(
        f"{resource}:{percent:.0f}%"
        for resource, _, _, percent in ctx.utilization_report().rows
        if percent > 0
    )
    progress(f"dens=max:{peak:.0%},avg:{average:.0%} util=[{used}]")
    if density["hot_regions"] > 0:
        progress(f"hotspot=({x},{y})")
    if peak <= UNROUTABLE_DENSITY:
        return True
    result["skip_reason"] = f"local density {peak:.0%} at ({x},{y})"
    print(
        f"\n    SKIP: {result['skip_reason']} exceeds {UNROUTABLE_DENSITY:.0%} -- likely unroutable"
    )
    return False


def bb_margin(ctx: Context) -> int:
    """Bounding-box margin, which must grow with the grid for nRoute."""
    return max(3, max(ctx.width, ctx.height) // 10)


def run_pnr(
    json_path: Path, chipdb: Path, *, placer: str, router: str, result: BenchmarkResult
) -> bool:
    """Fill `result` stage by stage. False means that the placement is too dense to route."""
    ctx = Context(chipdb=str(chipdb))
    clock = Stopwatch()
    ctx.load_design(str(json_path))
    result["load_time"] = clock.lap()
    result["cells"], result["nets"] = len(ctx.cells), len(ctx.nets)
    clock.lap()
    ctx.pack()
    result["pack_time"] = clock.lap()

    report_locked_ios(ctx)
    clock.lap()
    ctx.place(PlaceOptions(placer=Placer(placer), seed=42))
    result["place_time"] = clock.lap()
    if not is_routable(ctx, result):
        return False

    for net in ctx.nets:
        if is_clock(net):
            ctx.add_clock(net, freq_mhz=100.0)
    clock.lap()
    ctx.route(router=router, bb_margin=bb_margin(ctx))
    result["route_time"] = clock.lap()

    timing = ctx.timing_report(stage="routed")
    result["timing_time"] = clock.lap()
    result["fmax_mhz"] = timing.fmax_mhz
    result["wns_ns"] = timing.wns_ns
    result["tns_ns"] = timing.tns_ns
    result["failing_endpoints"] = timing.num_failing
    result["total_endpoints"] = timing.num_endpoints
    result["total_time"] = (
        result["load_time"]
        + result["pack_time"]
        + result["place_time"]
        + result["route_time"]
        + result["timing_time"]
    )
    return True


def synthesize_all(benchmarks: list[str]) -> dict[str, BenchmarkResult]:
    print("--- Phase 1: Yosys Synthesis ---")
    results: dict[str, BenchmarkResult] = {}
    for name in benchmarks:
        progress(f"  [{name}] synthesizing...")
        clock = Stopwatch()
        try:
            result = synthesize(name, OUTPUT_DIR / f"{name}.json")
        except RuntimeError as error:
            result = BenchmarkResult(status="synth_fail", error=str(error)[:200])
            print(f"FAILED ({clock.lap():.1f}s)\n    {result['error']}")
        else:
            print(
                f"OK  {result['luts']} LUT6, {result['dffs']} DFF, {result['ios']} IOs "
                f"({result['synth_time']:.1f}s)"
            )
        results[name] = result
    print()
    return results


def implement(
    name: str, result: BenchmarkResult, *, size: str | None, placer: str, router: str
) -> None:
    """Place and route one synthesised benchmark. A failure goes into `result`."""
    luts, dffs = result["luts"], result["dffs"]
    side = side_of(size) if size else grid_side(luts + dffs, ios=result["ios"])
    grid = f"{side}x{side}"
    print(f"  [{name}] needs {grid} grid for {luts} LUTs + {dffs} DFFs")
    try:
        chipdb = get_or_create_chipdb(side, OUTPUT_DIR)
    except RuntimeError as error:
        result["status"] = "chipdb_fail"
        print(f"  [{name}] FAILED: chipdb generation failed: {error}")
        return

    progress(f"  [{name}] ({luts} LUTs, {grid})")
    result["grid_size"] = grid
    clock = Stopwatch()
    try:
        ok = run_pnr(
            OUTPUT_DIR / f"{name}.json",
            chipdb,
            placer=placer,
            router=router,
            result=result,
        )
    except (ValueError, RuntimeError) as error:
        result["status"], result["error"] = "pnr_fail", str(error)[:200]
        print(f"ERROR: {str(error)[:100]}")
        return
    result["status"] = "ok" if ok else "pnr_fail"
    if ok:
        print(
            f"OK  place={result['place_time']:.2f}s route={result['route_time']:.2f}s "
            f"fmax={fmax_text(result)}MHz total={clock.lap():.2f}s"
        )
    else:
        print(f"FAILED ({clock.lap():.2f}s)")


def fmax_text(result: BenchmarkResult) -> str:
    fmax = result["fmax_mhz"]
    return "-" if fmax is None else f"{fmax:.1f}"


def print_synth_summary(results: dict[str, BenchmarkResult]) -> None:
    print("=" * 72)
    print(f"{'Benchmark':<20} {'Status':<10} {'LUT6':>8} {'DFF':>8}")
    print("-" * 72)
    for name, r in sorted(results.items()):
        luts, dffs = r.get("luts", "-"), r.get("dffs", "-")
        print(f"{name:<20} {r['status']:<10} {luts:>8} {dffs:>8}")
    print("=" * 72)


def print_summary(results: dict[str, BenchmarkResult]) -> None:
    print("=" * 100)
    print(
        f"{'Benchmark':<18} {'LUTs':>6} {'DFFs':>6} {'Grid':>8} {'Dens':>5} "
        f"{'Pack':>7} {'Place':>7} {'Route':>7} {'Total':>7} {'Fmax':>8} {'Status':<12}"
    )
    print("-" * 100)
    for name, r in sorted(results.items()):
        luts, dffs, grid = (
            r.get("luts", "-"),
            r.get("dffs", "-"),
            r.get("grid_size", "-"),
        )
        dens = f"{r['max_density_pct']:.0f}%" if "max_density_pct" in r else "-"
        stages = ["-"] * 5
        if r["status"] == "ok":
            times = r["pack_time"], r["place_time"], r["route_time"], r["total_time"]
            stages = [f"{seconds:.2f}s" for seconds in times] + [fmax_text(r)]
        pack, place, route, total, fmax = stages
        print(
            f"{name:<18} {luts:>6} {dffs:>6} {grid:>8} {dens:>5} "
            f"{pack:>7} {place:>7} {route:>7} {total:>7} {fmax:>8} {r['status']:<12}"
        )
    print("=" * 100)


def selected_benchmarks(names: str | None) -> list[str]:
    available = sorted(
        path.stem for path in VERILOG_DIR.glob("*.v") if path != RAM_PRIMITIVES
    )
    if not names:
        return available
    selected = [name.strip() for name in names.split(",")]
    for name in selected:
        if name not in available:
            raise typer.BadParameter(f"benchmark '{name}' not found in {VERILOG_DIR}")
    return selected


def main(
    *,
    size: Annotated[
        str | None, typer.Option(help="Chipdb grid size, such as 50x50")
    ] = None,
    benchmarks: Annotated[
        str | None, typer.Option(help="Comma-separated names (default: all)")
    ] = None,
    placer: Annotated[Literal["heap", "sa"], typer.Option()] = "heap",
    router: Annotated[Literal["nroute", "raster"], typer.Option()] = "nroute",
    synth_only: Annotated[bool, typer.Option("--synth-only")] = False,
) -> None:
    """Run VTR benchmarks."""
    names = selected_benchmarks(benchmarks)
    mode = f"fixed {size}" if size else "auto-sized"
    print("=" * 72)
    print(f"VTR Benchmark Suite -- Eisenjoch ({mode} grid, {placer} placer, {router})")
    print("=" * 72)
    print(f"Benchmarks: {', '.join(names)}\n")
    OUTPUT_DIR.mkdir(parents=True, exist_ok=True)

    results = synthesize_all(names)
    if synth_only:
        print_synth_summary(results)
        return

    print("--- Phase 2+3: Generate Chipdbs & Place & Route ---")
    for name, result in results.items():
        if result["status"] == "synth_ok":
            implement(name, result, size=size, placer=placer, router=router)
    print()
    (OUTPUT_DIR / "results.json").write_text(json.dumps(results, indent=2))
    print_summary(results)


if __name__ == "__main__":
    typer.run(main)
