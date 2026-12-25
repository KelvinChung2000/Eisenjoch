"""Compare placer and router arms on one design, each arm in its own process.

Usage: uv run python benchmark/drivers/compare.py <preset> [--design x.json] [--chipdb x.bin]

A fresh process per arm lets the Rust side read each arm's EISENJOCH_* knobs anew.
"""

import csv
import os
import re
import sys
import tempfile
import time
from collections.abc import Callable
from concurrent.futures import ProcessPoolExecutor
from dataclasses import asdict, dataclass, field, fields, replace
from enum import StrEnum, auto
from multiprocessing import get_context
from pathlib import Path
from typing import Annotated

import typer
from eisenjoch import Context, InitStrategy, PlaceOptions, Placer, Router
from io_placement import (
    CLOCK_PADS,
    io_cells,
    is_clock,
    lock_all_ios,
    lock_to_perimeter,
    try_lock,
)

ROOT = Path(__file__).resolve().parents[2]
OUTPUT_DIR = ROOT / "benchmark/output"
SV3 = OUTPUT_DIR / "stereovision3.json"
XC7_LARGE = ROOT / "chip_database/xc7_large.bin"
LOG_DIR = Path(tempfile.gettempdir()) / "eisenjoch_compare"

DIAG_LINE = re.compile(
    r"\[diag\] iter=\d+ .* p99=(\S+) max=(\S+) hot1\.01=(\d+) hot1\.2=(\d+) hot2=(\d+)"
)

type LockIos = Callable[[Context], int]
"""Locks IO cells before placement and returns how many it locked."""

type Value = str | float | None


def lock_nothing(_ctx: Context) -> int:
    return 0


def lock_one_clock(ctx: Context) -> int:
    """The router reaches the clock ladders only from a clock pad."""
    pads = [(x, y, "IO0") for x, y, _ in CLOCK_PADS]
    clocks = [cell for cell in io_cells(ctx) if is_clock(cell)]
    return int(any(try_lock(ctx, cell, pad) for cell in clocks for pad in pads))


def lock_perimeter(ctx: Context) -> int:
    cells = io_cells(ctx)
    return len(cells) - len(lock_to_perimeter(ctx, cells))


def lock_clocks_and_perimeter(ctx: Context) -> int:
    return len(io_cells(ctx)) - len(lock_all_ios(ctx))


@dataclass(frozen=True, kw_only=True)
class RouteOptions:
    router: Router
    max_iterations: int | None = 50
    skip_unplaced: bool = False


@dataclass(frozen=True, kw_only=True)
class Arm:
    label: str
    place: PlaceOptions
    route: RouteOptions | None = None
    lock_ios: LockIos = lock_nothing
    env: dict[str, str] = field(default_factory=dict)
    baseline: str
    on_request: bool = False


@dataclass(frozen=True, kw_only=True)
class Preset:
    arms: list[Arm]
    designs: tuple[Path, ...] = ()
    chipdbs: tuple[Path, ...] = ()


@dataclass(frozen=True, kw_only=True)
class Metrics:
    grid: str
    cells: int
    nets: int
    hpwl_locked_only: float
    hpwl_before_place: float
    locked_ios: int
    place_s: float
    ms_per_iter: int | None
    hpwl: float
    line_estimate: float
    congestion_cost: float
    max_density: float
    avg_density: float
    max_congestion: float
    avg_congestion: float
    hot_edges: int
    hotspot: str
    route_s: float | None = None
    place_and_route_s: float | None = None
    routed_wirelength: int | None = None
    max_congestion_after_route: float | None = None
    hpwl_per_routed: float | None = None
    line_per_routed: float | None = None
    route_error: str | None = None


@dataclass(frozen=True, kw_only=True)
class Diagnostics:
    """`R_eff / base` over the pipes in the last opt_trans iteration, from EISENJOCH_DIAG=1."""

    p99_reff: float
    max_reff: float
    hot1_01: int
    hot1_2: int
    hot2: int


@dataclass(frozen=True, kw_only=True)
class Result:
    arm: Arm
    wall_s: float
    log: Path
    metrics: Metrics | None
    diagnostics: Diagnostics | None
    error: str | None

    def row(self) -> dict[str, Value]:
        row: dict[str, Value] = {"arm": self.arm.label, "wall_s": self.wall_s}
        for kind, part in ((Metrics, self.metrics), (Diagnostics, self.diagnostics)):
            row |= asdict(part) if part else dict.fromkeys(f.name for f in fields(kind))
        return row | {"error": self.error, "log": str(self.log)}


def placer_arms(
    default: list[Placer],
    *,
    route: RouteOptions | None = None,
    lock_ios: LockIos = lock_nothing,
) -> list[Arm]:
    others = [placer for placer in Placer if placer not in default]
    return [
        Arm(
            label=placer,
            place=PlaceOptions(placer=placer),
            route=route,
            lock_ios=lock_ios,
            baseline=Placer.HEAP,
            on_request=placer in others,
        )
        for placer in default + others
    ]


OT_15 = PlaceOptions(placer=Placer.OPT_TRANS, max_iters=15, num_threads=8)
RASTER_UNTIL_DONE = RouteOptions(
    router=Router.RASTER, max_iterations=None, skip_unplaced=True
)


def graph_model_arms(
    *,
    baseline: str,
    route: RouteOptions | None = None,
    env: dict[str, str] | None = None,
) -> list[Arm]:
    tight = {"EISENJOCH_OT_CORRIDOR_TIGHT": "1"}
    models = ("flat", "disp", "disp_sparse", "span", "pip")
    arms = {model: (model, {}) for model in models} | {"flat_tight": ("flat", tight)}
    return [
        Arm(
            label=label,
            place=OT_15,
            route=route,
            env={"EISENJOCH_OT_GRAPH_MODEL": model} | knobs | (env or {}),
            baseline=baseline,
            on_request=model in ("span", "pip"),
        )
        for label, (model, knobs) in arms.items()
    ]


class PresetName(StrEnum):
    PLACE_ROUTE = auto()
    PLACERS = auto()
    CONGESTION = auto()
    HEAP_OT = auto()
    RASTER = auto()
    INIT_STRATEGY = auto()
    BPR_ALPHA = auto()
    GRAPH_MODELS = auto()
    GRAPH_MODELS_ROUTED = auto()


PRESETS = {
    PresetName.PLACE_ROUTE: Preset(
        arms=placer_arms(
            [Placer.HEAP, Placer.ELECTRO, Placer.OPT_TRANS],
            route=RouteOptions(router=Router.NROUTE),
            lock_ios=lock_one_clock,
        )
    ),
    PresetName.PLACERS: Preset(
        arms=placer_arms([Placer.HEAP, Placer.SA, Placer.OPT_TRANS, Placer.ELECTRO])
    ),
    PresetName.CONGESTION: Preset(
        arms=[
            Arm(
                label=f"{placer}_{weight}",
                place=PlaceOptions(placer=placer, seed=42, congestion_weight=weight),
                lock_ios=lock_perimeter,
                baseline=f"{placer}_0.0",
            )
            for placer in (Placer.HEAP, Placer.SA)
            for weight in (0.0, 0.5)
        ],
        designs=(OUTPUT_DIR / "diffeq1.json",),
        chipdbs=tuple(
            OUTPUT_DIR / f"benchmark_{side}x{side}.bin" for side in (30, 40, 50)
        ),
    ),
    PresetName.HEAP_OT: Preset(
        arms=[
            Arm(
                label=placer,
                place=PlaceOptions(placer=placer, seed=42, max_iters=max_iters),
                route=RouteOptions(router=Router.RASTER),
                baseline=Placer.HEAP,
            )
            for placer, max_iters in ((Placer.HEAP, None), (Placer.OPT_TRANS, 50))
        ],
        designs=(SV3,),
        chipdbs=(ROOT / "chip_database/xc7_exact.bin",),
    ),
    PresetName.RASTER: Preset(
        arms=placer_arms(
            [Placer.HEAP, Placer.OPT_TRANS],
            route=RouteOptions(router=Router.RASTER, skip_unplaced=True),
            lock_ios=lock_clocks_and_perimeter,
        )
    ),
    PresetName.INIT_STRATEGY: Preset(
        arms=[
            Arm(
                label=strategy,
                place=replace(OT_15, init_strategy=strategy),
                baseline=InitStrategy.RANDOM_BEL,
            )
            for strategy in (InitStrategy.RANDOM_BEL, InitStrategy.CENTROID)
        ],
        designs=(SV3,),
        chipdbs=(XC7_LARGE,),
    ),
    PresetName.BPR_ALPHA: Preset(
        arms=[
            Arm(
                label=f"bpr_{alpha}",
                place=OT_15,
                env={"EISENJOCH_OT_BPR_ALPHA": alpha},
                baseline="bpr_0.05",
            )
            for alpha in ("0.05", "0")
        ],
        designs=(SV3,),
        chipdbs=(XC7_LARGE,),
    ),
    PresetName.GRAPH_MODELS: Preset(
        arms=graph_model_arms(baseline="flat", env={"EISENJOCH_DIAG": "1"}),
        designs=(SV3,),
        chipdbs=(XC7_LARGE,),
    ),
    PresetName.GRAPH_MODELS_ROUTED: Preset(
        arms=[
            Arm(
                label=Placer.HEAP,
                place=PlaceOptions(placer=Placer.HEAP, max_iters=15),
                route=RASTER_UNTIL_DONE,
                baseline=Placer.HEAP,
            ),
            *graph_model_arms(baseline=Placer.HEAP, route=RASTER_UNTIL_DONE),
        ],
        designs=(SV3,),
        chipdbs=(XC7_LARGE,),
    ),
}


def measure(arm: Arm, chipdb: Path, design: Path) -> Metrics:
    ctx = Context(chipdb=str(chipdb))
    ctx.load_design(str(design))
    ctx.pack()
    hpwl_locked_only, hpwl_before_place = ctx.total_hpwl_locked_only(), ctx.total_hpwl()
    locked_ios = arm.lock_ios(ctx)

    start = time.perf_counter()
    ctx.place(arm.place)
    place_s = time.perf_counter() - start

    density = ctx.placement_density(window=10)
    congestion = ctx.congestion_estimate(threshold=0.5)
    max_iters = arm.place.max_iters
    placed = Metrics(
        grid=f"{ctx.width}x{ctx.height}",
        cells=len(ctx.cells),
        nets=len(ctx.nets),
        hpwl_locked_only=hpwl_locked_only,
        hpwl_before_place=hpwl_before_place,
        locked_ios=locked_ios,
        place_s=place_s,
        ms_per_iter=int(place_s * 1000 / max_iters) if max_iters else None,
        hpwl=ctx.total_hpwl(),
        line_estimate=ctx.total_line_estimate(),
        congestion_cost=ctx.total_congestion_cost(),
        max_density=density["max_density"],
        avg_density=density["avg_density"],
        max_congestion=congestion["max_congestion"],
        avg_congestion=congestion["avg_congestion"],
        hot_edges=len(congestion["hot_edges"]),
        hotspot=str(congestion["hotspot"]),
    )
    return measure_route(ctx, arm.route, placed) if arm.route else placed


def measure_route(ctx: Context, route: RouteOptions, placed: Metrics) -> Metrics:
    """A failed route is a result: the row has its error and its partial wirelength."""
    route_error = None
    start = time.perf_counter()
    try:
        ctx.route(
            router=route.router,
            max_iterations=route.max_iterations,
            skip_unplaced=route.skip_unplaced,
        )
    except (ValueError, RuntimeError) as error:
        route_error = str(error)
    route_s = time.perf_counter() - start
    routed = ctx.total_routed_wirelength()
    congestion = ctx.congestion_estimate(threshold=0.5)
    return replace(
        placed,
        route_s=route_s,
        place_and_route_s=placed.place_s + route_s,
        routed_wirelength=routed,
        max_congestion_after_route=congestion["max_congestion"],
        hpwl_per_routed=placed.hpwl / routed if routed else None,
        line_per_routed=placed.line_estimate / routed if routed else None,
        route_error=route_error,
    )


def worker(arm: Arm, chipdb: Path, design: Path, log: Path) -> Metrics:
    with log.open("w") as stream:
        print(arm, file=stream, flush=True)
        os.dup2(stream.fileno(), sys.stdout.fileno())
        os.dup2(stream.fileno(), sys.stderr.fileno())
    os.environ.update(arm.env)
    try:
        return measure(arm, chipdb, design)
    except BaseException as error:  # noqa: BLE001 - a Rust panic is no Exception and cannot be pickled
        raise RuntimeError(f"{type(error).__name__}: {error}") from None


def last_diagnostics(log: Path) -> Diagnostics | None:
    found = DIAG_LINE.findall(log.read_text())
    if not found:
        return None
    p99, peak, hot1_01, hot1_2, hot2 = found[-1]
    return Diagnostics(
        p99_reff=float(p99),
        max_reff=float(peak),
        hot1_01=int(hot1_01),
        hot1_2=int(hot1_2),
        hot2=int(hot2),
    )


def run_arm(arm: Arm, *, chipdb: Path, design: Path, out: Path) -> Result:
    log = out / f"{arm.label}.log"
    metrics, error = None, None
    start = time.perf_counter()
    with ProcessPoolExecutor(max_workers=1, mp_context=get_context("spawn")) as pool:
        try:
            metrics = pool.submit(worker, arm, chipdb, design, log).result()
        except RuntimeError as failure:
            error = str(failure)
    return Result(
        arm=arm,
        wall_s=time.perf_counter() - start,
        log=log,
        metrics=metrics,
        diagnostics=last_diagnostics(log),
        error=error,
    )


def value_text(value: Value, baseline: Value) -> str:
    if value is None:
        return "-"
    text = f"{value:.3f}" if isinstance(value, float) else str(value)
    if isinstance(value, str) or isinstance(baseline, str) or not baseline:
        return text
    return f"{text} ({(value - baseline) / abs(baseline):+.1%})"


def print_table(results: list[Result]) -> None:
    """One line per metric, one column per arm, with the change from the arm's baseline."""
    rows = {result.arm.label: result.row() for result in results}
    baselines = [rows.get(result.arm.baseline, {}) for result in results]
    texts = ("arm", "route_error", "error", "log")
    names = [name for name in next(iter(rows.values())) if name not in texts]
    print(f"{'':<27}" + "".join(f"{label:>26}" for label in rows))
    for name in names:
        if any(row[name] is not None for row in rows.values()):
            values = [
                value_text(row[name], None if row is base else base.get(name))
                for row, base in zip(rows.values(), baselines, strict=True)
            ]
            print(f"{name:<27}" + "".join(f"{value:>26}" for value in values))


def existing(path: Path | None, option: str, tried: tuple[Path, ...]) -> Path:
    if path is None:
        if not tried:
            raise typer.BadParameter(f"this preset has no default. Pass {option}.")
        path = next((each for each in tried if each.exists()), tried[-1])
    if not path.exists():
        raise typer.BadParameter(f"{path} does not exist. Pass {option}.")
    return path


def selected_arms(preset: Preset, labels: list[str]) -> list[Arm]:
    by_label = {arm.label: arm for arm in preset.arms}
    unknown = [label for label in labels if label not in by_label]
    if unknown:
        raise typer.BadParameter(
            f"no arm {', '.join(unknown)}. Choose from {', '.join(by_label)}."
        )
    return [by_label[label] for label in labels] or [
        arm for arm in preset.arms if not arm.on_request
    ]


def main(
    name: Annotated[PresetName, typer.Argument(metavar="PRESET")],
    *,
    chipdb: Annotated[Path | None, typer.Option(help="Chip database .bin")] = None,
    design: Annotated[Path | None, typer.Option(help="Yosys JSON design")] = None,
    arm: Annotated[list[str] | None, typer.Option(help="Run only these arms")] = None,
    seed: Annotated[int | None, typer.Option(help="Seed of every arm")] = None,
    max_iters: Annotated[
        int | None, typer.Option(min=1, help="Placer iterations of every arm")
    ] = None,
    out: Annotated[
        Path, typer.Option(help="Folder for <preset>/results.csv and one log per arm")
    ] = LOG_DIR,
) -> None:
    """Run the arms of PRESET one after the other and report every metric. Exit 1 if an arm fails."""
    preset = PRESETS[name]
    chipdb = existing(chipdb, "--chipdb", preset.chipdbs)
    design = existing(design, "--design", preset.designs)
    out = out / name
    out.mkdir(parents=True, exist_ok=True)
    print(f"Preset: {name}\nDesign: {design}\nChipdb: {chipdb}")

    results: list[Result] = []
    for each in selected_arms(preset, arm or []):
        place = replace(
            each.place,
            seed=each.place.seed if seed is None else seed,
            max_iters=max_iters or each.place.max_iters,
        )
        print(f"--- {each.label} {each.env}", flush=True)
        result = run_arm(
            replace(each, place=place), chipdb=chipdb, design=design, out=out
        )
        results.append(result)
        if result.metrics and result.metrics.route_error:
            print(f"    Route failed: {result.metrics.route_error}")
        if result.error:
            print(f"    FAILED: {result.error} (log: {result.log})")

    print_table(results)
    with (out / "results.csv").open("w", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=list(results[0].row()))
        writer.writeheader()
        writer.writerows(result.row() for result in results)
    print(f"CSV: {out / 'results.csv'}")
    if any(result.error for result in results):
        raise typer.Exit(1)


if __name__ == "__main__":
    typer.run(main)
