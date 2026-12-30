"""The stages of the P&R flow that the command lines share."""

import json
import sys
from collections.abc import Callable, Generator
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path  # noqa: TC003
from typing import TYPE_CHECKING, NoReturn

try:
    import typer
except ImportError:
    sys.exit("Error: typer is required for the CLI. Run with `uv run --extra cli`.")

import eisenjoch
from eisenjoch.config_loops import break_loops, load_fabric
from eisenjoch.place_options import PlaceOptions, Router

if TYPE_CHECKING:
    from eisenjoch import Context, TimingReport

NEXTPNR_DEFAULT_TARGET_MHZ = 12.0

EISENJOCH_ERRORS = (RuntimeError, ValueError, OSError)
"""What the bindings raise on bad input, a failed stage or an unreadable file."""

type Say = Callable[[str], None]


@dataclass(frozen=True, kw_only=True)
class Constraints:
    """The files and the clock that constrain a design before packing and placement."""

    pcf: Path | None = None
    clock_skew: Path | None = None
    regions: Path | None = None
    checkpoint: Path | None = None
    sdc: Path | None = None
    freq_mhz: float | None = None

    def check(self) -> None:
        reject(
            "--freq and --sdc both define clocks; put create_clock in the SDC",
            when=self.freq_mhz is not None and self.sdc is not None,
        )

    @property
    def define_clocks(self) -> bool:
        return self.freq_mhz is not None or self.sdc is not None


@dataclass(frozen=True, kw_only=True)
class Results:
    """The files that a routed design is written to."""

    report: Path | None = None
    routed: Path | None = None
    sdf: Path | None = None
    fasm: Path | None = None
    annotate_fasm: bool = False
    part: str | None = None
    timing_allow_fail: bool = False

    def check(self) -> None:
        reject(
            "--annotate-fasm requires --fasm PATH",
            when=self.annotate_fasm and self.fasm is None,
        )
        reject(
            "--part requires --annotate-fasm",
            when=self.part is not None and not self.annotate_fasm,
        )

    def prepare_names(self, ctx: Context) -> None:
        if self.fasm is None:
            return
        with reporting("Error creating context"):
            ctx.require_fasm_names()
            if self.annotate_fasm:
                ctx.fasm_part(self.part)

    def write(self, ctx: Context, *, timed: bool, say: Say) -> None:
        timing = report_timing(ctx, report=self.report) if timed else None
        export_netlist(ctx, self.routed, what="routed design", say=say)
        export(self.sdf, lambda: routed_sdf(ctx), what="SDF", say=say)
        if timing is not None:
            require_met_timing(timing, allow_fail=self.timing_allow_fail)
        export(
            self.fasm,
            lambda: (
                ctx.annotated_fasm_text(self.part)
                if self.annotate_fasm
                else ctx.fasm_text()
            ),
            what="FASM",
            say=say,
        )


def export_netlist(ctx: Context, path: Path | None, *, what: str, say: Say) -> None:
    """Write *ctx* as the `pnr` dialect to a `.mlir` file, or else as nextpnr JSON."""
    is_mlir = path is not None and path.suffix == ".mlir"
    export(path, ctx.routed_mlir if is_mlir else ctx.routed_json, what=what, say=say)


def fail(message: str) -> NoReturn:
    typer.echo(message, err=True)
    raise typer.Exit(1)


def reject(message: str, *, when: bool) -> None:
    if when:
        fail(f"Error: {message}")


def required[T](value: T | None, message: str) -> T:
    if value is None:
        fail(f"Error: {message}")
    return value


@contextmanager
def reporting(
    failure: str, *also: type[Exception], fatal: bool = True
) -> Generator[None]:
    """Print an Eisenjoch error of the block after *failure*, and exit 1 if *fatal*."""
    try:
        yield
    except (*EISENJOCH_ERRORS, *also) as error:
        typer.echo(f"{failure}: {error}", err=True)
        if fatal:
            raise typer.Exit(1) from error


def check_router(
    router: Router, *, native_router2: Path | None, timing_driven: bool
) -> None:
    reject(
        "--router native-router2 requires --native-router2 PATH",
        when=router == Router.NATIVE_ROUTER2 and native_router2 is None,
    )
    reject(
        "--native-router2 requires --router native-router2",
        when=native_router2 is not None and router != Router.NATIVE_ROUTER2,
    )
    reject(
        f"router {router} is not timing-driven; pass --router nroute "
        "or --no-timing-driven",
        when=timing_driven and router != Router.NROUTE,
    )


def open_context(
    *, chipdb: Path | None, device: str | None = None, package: str | None = None
) -> Context:
    with reporting("Error creating context"):
        return eisenjoch.Context(
            chipdb=None if chipdb is None else str(chipdb),
            device=device,
            package=package,
        )


def load_and_pack(
    ctx: Context,
    netlist: Path,
    constraints: Constraints,
    *,
    min_ii: int | None,
    timed: bool,
    timing_driven: bool,
    force: bool,
    say: Say,
) -> None:
    with reporting("Error loading design"):
        ctx.load_design(str(netlist))
    say(
        f"Loaded design: {ctx.width}x{ctx.height} grid, {len(ctx.cells)} cells, {len(ctx.nets)} nets"
    )
    apply_constraints(ctx, constraints, force=force, say=say)
    with reporting("Packer error"):
        say("Running packer...")
        ctx.pack(min_ii=min_ii)
    if constraints.sdc is not None:
        with reporting("Error loading SDC constraints"):
            ctx.apply_sdc(sdc=constraints.sdc.read_text())
        say(f"Loaded SDC constraints from {constraints.sdc}")
    elif timed:
        constrain_clocks(
            ctx,
            target_mhz=NEXTPNR_DEFAULT_TARGET_MHZ
            if constraints.freq_mhz is None
            else constraints.freq_mhz,
            timing_driven=timing_driven,
            say=say,
        )


def set_clock_skew(ctx: Context, table: Path | None) -> None:
    if table is not None:
        with reporting("Error loading the clock skew table"):
            ctx.set_clock_skew(table=table.read_text())


def apply_constraints(
    ctx: Context, constraints: Constraints, *, force: bool, say: Say
) -> None:
    if constraints.pcf is not None:
        with reporting("Error loading PCF constraints"):
            applied = ctx.apply_pcf(pcf=constraints.pcf.read_text())
        for line in applied:
            say(line)
    set_clock_skew(ctx, constraints.clock_skew)
    if constraints.regions is not None:
        with reporting(
            "Error loading constraints", KeyError, TypeError, fatal=not force
        ):
            regions = json.loads(constraints.regions.read_text()).get("regions", [])
            for region in regions:
                rects = [[r["x0"], r["y0"], r["x1"], r["y1"]] for r in region["rects"]]
                index = ctx.add_region(region["name"], rects)
                for cell in region.get("cells", []):
                    ctx.constrain_cell_to_region(cell, index)
            say(f"Loaded {len(regions)} region constraints")
    if constraints.checkpoint is not None:
        with reporting("Error loading checkpoint", fatal=not force):
            ctx.load_checkpoint(str(constraints.checkpoint))
            say("Loaded checkpoint for incremental P&R")


def constrain_clocks(
    ctx: Context, *, target_mhz: float, timing_driven: bool, say: Say
) -> None:
    with reporting("Error constraining clocks"):
        clocks = ctx.constrain_clocks(freq_mhz=target_mhz)
    reject(
        "no net drives a register clock pin, so timing-driven P&R "
        "has no clock; check that the chipdb has cell timing, or pass "
        "--no-timing-driven",
        when=timing_driven and not clocks,
    )
    say(
        f"Clocks {', '.join(clocks) or 'none'}, each without a constraint "
        f"now at {target_mhz} MHz"
    )


def snapshots(ctx: Context, *, directory: Path | None, say: Say) -> Say:
    """Return a writer of `<stage>.json`, which does nothing without a *directory*.

    It writes by rename, so a reader never sees a partial file.
    """
    if directory is None:
        return lambda _: None
    directory.mkdir(parents=True, exist_ok=True)

    def write(stage: str) -> None:
        target = directory / f"{stage}.json"
        partial = directory / f".{stage}.json.partial"
        partial.write_text(ctx.routed_json())
        partial.replace(target)
        say(f"Wrote snapshot {target}")

    return write


def place(
    ctx: Context, options: PlaceOptions, *, timing_driven: bool, snapshot: Say, say: Say
) -> None:
    say(f"Running placer ({options.placer})...")
    ctx.place(options)
    snapshot("1-placed")
    say(f"Running refinement (timing-driven: {timing_driven})...")
    ctx.refine(
        timing_driven=timing_driven, crit_norm="wns_relaxed", delay_model="exact_search"
    )
    snapshot("2-refined")
    if timing_driven:
        say("Optimising the placed design...")
        typer.echo(f"Physical optimisation: {ctx.phys_opt()}")


def route(
    ctx: Context,
    router: Router,
    *,
    native_router2: Path | None,
    timing_driven: bool,
    seed: int,
    break_config_loops: Path | None,
    refine_passes: int = 0,
    say: Say,
) -> None:
    say(f"Running router ({router})...")
    ctx.route(
        router=router,
        timing_driven=timing_driven,
        native_binary=None if native_router2 is None else str(native_router2),
        seed=seed,
    )
    if refine_passes:
        delays = ctx.refine_routed_timing(refine_passes)
        typer.echo(
            f"Modeled route timing: {delays[0] / 1000:.3f} ns → {delays[-1] / 1000:.3f} ns"
        )
    if break_config_loops is not None:
        tie_config_loops(ctx, project=break_config_loops)


def tie_config_loops(ctx: Context, *, project: Path) -> None:
    breaks = break_loops(
        ctx,
        load_fabric(
            project / "pips.txt", project / "bel.v2.txt", project / "bitStreamSpec.csv"
        ),
    )
    typer.echo(
        f"Registered {len(breaks.registered)} unused BEL(s) on config-0 loops: "
        f"{', '.join(breaks.registered)}"
    )
    typer.echo(
        f"Routed GND onto {len(breaks.tied)} wire(s) of config-0 loops: "
        f"{', '.join(breaks.tied)}"
    )


def report_timing(ctx: Context, *, report: Path | None) -> TimingReport:
    with reporting("Timing analysis error"):
        timing = ctx.timing_report(stage="routed")
    typer.echo(str(timing))
    if report is not None:
        report.write_text(timing.nextpnr_json)
    return timing


def routed_sdf(ctx: Context) -> str:
    from eisenjoch.sdf_export import sdf_text  # noqa: PLC0415

    return sdf_text(ctx.routed_back_annotation())


def export(
    target: Path | None, render: Callable[[], str], *, what: str, say: Say
) -> None:
    if target is None:
        return
    with reporting(f"Error writing {what}"):
        target.write_text(render())
    say(f"Wrote {what} to {target}")


def require_met_timing(timing: TimingReport, *, allow_fail: bool) -> None:
    failures = timing_failures(timing)
    for failure in failures:
        typer.echo(f"Timing check failed: {failure}", err=True)
    reject(
        "timing constraints not met, so no FASM is written; "
        "pass --timing-allow-fail to accept",
        when=bool(failures) and not allow_fail,
    )


def timing_failures(timing: TimingReport) -> list[str]:
    """Return one message per failed sign-off check; an empty list means timing is met."""
    failures = []
    if timing.num_endpoints == 0:
        failures.append("no setup endpoint is constrained; check the clock definitions")
    if timing.num_failing > 0:
        failures.append(
            f"setup WNS {timing.wns_ns:.3f} ns, {timing.num_failing}/{timing.num_endpoints} endpoints failing"
        )
    if timing.num_hold_failing > 0:
        failures.append(
            f"hold WNS {timing.hold_wns_ns:.3f} ns, {timing.num_hold_failing}/{timing.num_hold_endpoints} endpoints failing"
        )
    return failures
