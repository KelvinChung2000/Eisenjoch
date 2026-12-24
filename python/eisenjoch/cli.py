"""CLI for Eisenjoch's Rust Himbächel flow."""

import json
import sys
from collections.abc import Callable, Generator
from contextlib import contextmanager
from pathlib import Path  # noqa: TC003
from typing import TYPE_CHECKING, Annotated, NoReturn

try:
    import typer
except ImportError:
    sys.exit("Error: typer is required for the CLI. Run with `uv run --extra cli`.")

import eisenjoch
from eisenjoch.config_loops import break_loops, load_fabric
from eisenjoch.place_options import PlaceOptions, Placer, Router

if TYPE_CHECKING:
    from eisenjoch import Context, TimingReport

NEXTPNR_DEFAULT_TARGET_MHZ = 12.0

EISENJOCH_ERRORS = (RuntimeError, ValueError, OSError)
"""What the bindings raise on bad input, a failed stage or an unreadable file."""

type Say = Callable[[str], None]

app = typer.Typer(
    name="eisenjoch",
    help="FPGA place-and-route for Himbächel chip databases",
    add_completion=False,
)


def fail(message: str) -> NoReturn:
    typer.echo(message, err=True)
    raise typer.Exit(1)


def reject(message: str, *, when: bool) -> None:
    if when:
        fail(f"Error: {message}")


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


@app.command()
def main(  # noqa: PLR0913
    *,
    device: Annotated[str | None, typer.Option(help="Target device name")] = None,
    chipdb: Annotated[Path | None, typer.Option(help="ChipDB binary path")] = None,
    netlist: Annotated[
        Path | None, typer.Option("--json", help="Input Yosys JSON netlist")
    ] = None,
    placer: Annotated[Placer, typer.Option(help="Placer algorithm")] = Placer.HEAP,
    router: Annotated[Router, typer.Option(help="Router algorithm")] = Router.NROUTE,
    native_router2: Annotated[
        Path | None,
        typer.Option(help="Path to a Python-enabled nextpnr-generic executable"),
    ] = None,
    route_refine_passes: Annotated[
        int,
        typer.Option(
            min=0,
            help="Post-route delay refinement passes for combinational LUT6/IOB designs",
        ),
    ] = 0,
    seed: Annotated[int, typer.Option(help="Random seed")] = 1,
    freq: Annotated[
        float | None,
        typer.Option(
            help="Clock frequency (MHz) for every register clock net; without it and "
            "without --sdc, nextpnr's default target of 12 MHz"
        ),
    ] = None,
    package: Annotated[str | None, typer.Option(help="Package name")] = None,  # noqa: ARG001
    speed: Annotated[str | None, typer.Option(help="Speed grade")] = None,  # noqa: ARG001
    sdc: Annotated[Path | None, typer.Option(help="SDC constraints file")] = None,
    pcf: Annotated[
        Path | None,
        typer.Option(help="FABulous physical constraints file, applied before packing"),
    ] = None,
    clock_skew: Annotated[
        Path | None,
        typer.Option(
            help="Clock skew table of the part (JSON); without it every clock is ideal"
        ),
    ] = None,
    report: Annotated[
        Path | None, typer.Option(help="Timing/utilization report (JSON)")
    ] = None,
    write: Annotated[
        Path | None, typer.Option(help="Write the routed design as nextpnr JSON")
    ] = None,
    snapshot_dir: Annotated[
        Path | None,
        typer.Option(
            help="Write the design as nextpnr JSON after placement, refinement and routing"
        ),
    ] = None,
    sdf: Annotated[
        Path | None, typer.Option(help="Write routed delays as SDF 3.0")
    ] = None,
    fasm: Annotated[
        Path | None,
        typer.Option(
            help="Write the configured features as FASM, named by the FASM section of the chipdb"
        ),
    ] = None,
    annotate_fasm: Annotated[
        bool,
        typer.Option(
            "--annotate-fasm",
            help="Name the part, the site of each cell and the net of each route in the FASM",
        ),
    ] = False,
    part: Annotated[
        str | None,
        typer.Option(
            help="Part that the annotated FASM names, for a chipdb of several parts"
        ),
    ] = None,
    break_config_loops: Annotated[
        Path | None,
        typer.Option(
            exists=True,
            file_okay=False,
            help="FABulous .FABulous directory with pips.txt, bel.v2.txt and bitStreamSpec.csv; "
            "after routing, route GND onto each loop that unset config latches close",
        ),
    ] = None,
    verbose: Annotated[
        bool, typer.Option("-v", "--verbose", help="Verbose output")
    ] = False,
    debug: Annotated[bool, typer.Option("--debug", help="Debug output")] = False,  # noqa: ARG001
    force: Annotated[
        bool, typer.Option("--force", help="Force continue on errors")
    ] = False,
    timing_driven: Annotated[
        bool, typer.Option(help="Timing-driven refinement and routing (nroute only)")
    ] = True,
    timing_allow_fail: Annotated[
        bool,
        typer.Option(
            "--timing-allow-fail",
            help="Exit 0 and write the FASM despite negative setup or hold slack",
        ),
    ] = False,
    vopt: Annotated[  # noqa: ARG001
        list[str] | None,
        typer.Option("-o", "--vopt", help="Arch-specific options (key=value)"),
    ] = None,
    min_ii: Annotated[
        int | None,
        typer.Option(
            min=1,
            help="Initiation interval of the modulo schedule on a multi-context FABulous "
            "fabric; default max(ceil(cells / real BELs), 1)",
        ),
    ] = None,
    packer_plugin: Annotated[  # noqa: ARG001
        Path | None, typer.Option(help="Packer plugin (.so/.dll or .py)")
    ] = None,
    placer_plugin: Annotated[Path | None, typer.Option(help="Placer plugin")] = None,  # noqa: ARG001
    router_plugin: Annotated[Path | None, typer.Option(help="Router plugin")] = None,  # noqa: ARG001
    constraints: Annotated[
        Path | None, typer.Option(help="Region constraints JSON file")
    ] = None,
    checkpoint: Annotated[
        Path | None, typer.Option(help="Load reference checkpoint for incremental P&R")
    ] = None,
    save_checkpoint: Annotated[
        Path | None, typer.Option(help="Save checkpoint after P&R")
    ] = None,
    script: Annotated[
        Path | None, typer.Option(help="Run Python script with pre-loaded ctx")
    ] = None,
) -> None:
    """Run the Rust FPGA place-and-route flow."""
    say: Say = typer.echo if verbose else lambda _: None

    reject(
        "Either --chipdb or --device must be specified",
        when=chipdb is None and device is None,
    )
    reject(
        "Either --json or --script must be specified",
        when=netlist is None and script is None,
    )
    ctx = open_context(
        chipdb=chipdb,
        device=device,
        names_fasm=fasm is not None,
        annotate_fasm=annotate_fasm,
        part=part,
    )
    if script is not None:
        run_script(ctx, script)
        return

    reject(
        "--freq and --sdc both define clocks; put create_clock in the SDC",
        when=freq is not None and sdc is not None,
    )
    reject(
        "--router native-router2 requires --native-router2 PATH",
        when=router == Router.NATIVE_ROUTER2 and native_router2 is None,
    )
    reject(
        "--native-router2 requires --router native-router2",
        when=native_router2 is not None and router != Router.NATIVE_ROUTER2,
    )
    reject("--annotate-fasm requires --fasm PATH", when=annotate_fasm and fasm is None)
    reject(
        "--part requires --annotate-fasm", when=part is not None and not annotate_fasm
    )
    reject(
        f"router {router} is not timing-driven; pass --router nroute "
        "or --no-timing-driven",
        when=timing_driven and router != Router.NROUTE,
    )

    with reporting("Error loading design"):
        ctx.load_design(str(netlist))
    say(
        f"Loaded design: {ctx.width}x{ctx.height} grid, {len(ctx.cells)} cells, {len(ctx.nets)} nets"
    )
    apply_constraints(
        ctx,
        pcf=pcf,
        clock_skew=clock_skew,
        regions=constraints,
        checkpoint=checkpoint,
        force=force,
        say=say,
    )
    with reporting("Packer error"):
        say("Running packer...")
        ctx.pack(min_ii=min_ii)

    timed = timing_driven or report is not None or freq is not None or sdc is not None
    if sdc is not None:
        with reporting("Error loading SDC constraints"):
            ctx.apply_sdc(sdc=sdc.read_text())
        say(f"Loaded SDC constraints from {sdc}")
    elif timed:
        constrain_clocks(
            ctx,
            target_mhz=NEXTPNR_DEFAULT_TARGET_MHZ if freq is None else freq,
            timing_driven=timing_driven,
            say=say,
        )

    snapshot = snapshots(ctx, directory=snapshot_dir, say=say)
    with reporting("P&R error", fatal=not force):
        place(
            ctx,
            PlaceOptions(placer=placer, seed=seed),
            timing_driven=timing_driven,
            snapshot=snapshot,
            say=say,
        )

        say(f"Running router ({router})...")
        ctx.route(
            router=router,
            timing_driven=timing_driven,
            native_binary=None if native_router2 is None else str(native_router2),
            seed=seed,
        )
        if route_refine_passes:
            delays = ctx.refine_routed_timing(route_refine_passes)
            typer.echo(
                f"Modeled route timing: {delays[0] / 1000:.3f} ns → {delays[-1] / 1000:.3f} ns"
            )
        if break_config_loops is not None:
            tie_config_loops(ctx, project=break_config_loops)
        snapshot("3-routed")

    if save_checkpoint is not None:
        with reporting("Error saving checkpoint", fatal=False):
            ctx.save_checkpoint(str(save_checkpoint))
            say(f"Saved checkpoint to {save_checkpoint}")

    timing = report_timing(ctx, report=report) if timed else None
    export(write, ctx.routed_json, what="routed JSON", say=say)
    export(sdf, lambda: routed_sdf(ctx), what="SDF", say=say)
    if timing is not None:
        require_met_timing(timing, allow_fail=timing_allow_fail)
    export(
        fasm,
        lambda: ctx.annotated_fasm_text(part) if annotate_fasm else ctx.fasm_text(),
        what="FASM",
        say=say,
    )
    say("Done.")


def open_context(
    *,
    chipdb: Path | None,
    device: str | None,
    names_fasm: bool,
    annotate_fasm: bool,
    part: str | None,
) -> Context:
    with reporting("Error creating context"):
        ctx = eisenjoch.Context(
            chipdb=None if chipdb is None else str(chipdb), device=device
        )
        if names_fasm:
            ctx.require_fasm_names()
            if annotate_fasm:
                ctx.fasm_part(part)
    return ctx


def run_script(ctx: Context, script: Path) -> None:
    try:
        exec(script.read_text(), {"ctx": ctx, "eisenjoch": eisenjoch})  # noqa: S102
    except Exception as error:
        typer.echo(f"Script error: {error}", err=True)
        raise typer.Exit(1) from error


def apply_constraints(
    ctx: Context,
    *,
    pcf: Path | None,
    clock_skew: Path | None,
    regions: Path | None,
    checkpoint: Path | None,
    force: bool,
    say: Say,
) -> None:
    if pcf is not None:
        with reporting("Error loading PCF constraints"):
            applied = ctx.apply_pcf(pcf=pcf.read_text())
        for line in applied:
            say(line)
    if clock_skew is not None:
        with reporting("Error loading the clock skew table"):
            ctx.set_clock_skew(table=clock_skew.read_text())
    if regions is not None:
        with reporting(
            "Error loading constraints", KeyError, TypeError, fatal=not force
        ):
            constraints = json.loads(regions.read_text()).get("regions", [])
            for region in constraints:
                rects = [[r["x0"], r["y0"], r["x1"], r["y1"]] for r in region["rects"]]
                index = ctx.add_region(region["name"], rects)
                for cell in region.get("cells", []):
                    ctx.constrain_cell_to_region(cell, index)
            say(f"Loaded {len(constraints)} region constraints")
    if checkpoint is not None:
        with reporting("Error loading checkpoint", fatal=not force):
            ctx.load_checkpoint(str(checkpoint))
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


def cli() -> None:
    """Entry point for console_scripts."""
    app()


if __name__ == "__main__":
    cli()
