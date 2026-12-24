"""CLI for Eisenjoch's Rust Himbächel flow."""

try:
    import typer
except ImportError:
    import sys

    print(
        "Error: typer is required for the CLI. Run with `uv run --extra cli`.",
        file=sys.stderr,
    )
    sys.exit(1)

from pathlib import Path
from typing import TYPE_CHECKING

from eisenjoch.config_loops import break_loops, load_fabric
from eisenjoch.place_options import Placer, Router

if TYPE_CHECKING:
    from eisenjoch import Context, TimingReport

NEXTPNR_DEFAULT_TARGET_MHZ = 12.0

# What the bindings raise on bad input, a failed stage, or an unreadable file.
EISENJOCH_ERRORS = (RuntimeError, ValueError, OSError)

app = typer.Typer(
    name="eisenjoch",
    help="FPGA place-and-route for Himbächel chip databases",
    add_completion=False,
)


@app.command()
def main(
    device: str | None = typer.Option(None, help="Target device name"),
    chipdb: Path | None = typer.Option(None, help="ChipDB binary path"),
    json: Path | None = typer.Option(None, "--json", help="Input Yosys JSON netlist"),
    placer: Placer = typer.Option(Placer.HEAP, help="Placer algorithm"),
    router: Router = typer.Option(Router.NROUTE, help="Router algorithm"),
    native_router2: Path | None = typer.Option(
        None, help="Path to a Python-enabled nextpnr-generic executable"
    ),
    route_refine_passes: int = typer.Option(
        0,
        min=0,
        help="Post-route delay refinement passes for combinational LUT6/IOB designs",
    ),
    seed: int = typer.Option(1, help="Random seed"),
    freq: float | None = typer.Option(
        None,
        help="Clock frequency (MHz) for every register clock net; without it and "
        "without --sdc, nextpnr's default target of 12 MHz",
    ),
    package: str | None = typer.Option(None, help="Package name"),
    speed: str | None = typer.Option(None, help="Speed grade"),
    sdc: Path | None = typer.Option(None, help="SDC constraints file"),
    pcf: Path | None = typer.Option(
        None, help="FABulous physical constraints file, applied before packing"
    ),
    clock_skew: Path | None = typer.Option(
        None,
        "--clock-skew",
        help="Clock skew table of the part (JSON); without it every clock is ideal",
    ),
    report: Path | None = typer.Option(None, help="Timing/utilization report (JSON)"),
    write: Path | None = typer.Option(
        None, help="Write the routed design as nextpnr JSON"
    ),
    snapshot_dir: Path | None = typer.Option(
        None,
        "--snapshot-dir",
        help="Write the design as nextpnr JSON after placement, refinement and routing",
    ),
    sdf: Path | None = typer.Option(None, help="Write routed delays as SDF 3.0"),
    fasm: Path | None = typer.Option(
        None, help="Write the configured features as FASM, named by the FASM section of the chipdb"
    ),
    annotate_fasm: bool = typer.Option(
        False,
        "--annotate-fasm",
        help="Name the part, the site of each cell and the net of each route in the FASM",
    ),
    part: str | None = typer.Option(
        None, help="Part that the annotated FASM names, for a chipdb of several parts"
    ),
    break_config_loops: Path | None = typer.Option(
        None,
        "--break-config-loops",
        exists=True,
        file_okay=False,
        help="FABulous .FABulous directory with pips.txt, bel.v2.txt and bitStreamSpec.csv; "
        "after routing, route GND onto each loop that unset config latches close",
    ),
    verbose: bool = typer.Option(False, "-v", "--verbose", help="Verbose output"),
    debug: bool = typer.Option(False, "--debug", help="Debug output"),
    force: bool = typer.Option(False, "--force", help="Force continue on errors"),
    timing_driven: bool = typer.Option(
        True,
        "--timing-driven/--no-timing-driven",
        help="Timing-driven refinement and routing (nroute only)",
    ),
    timing_allow_fail: bool = typer.Option(
        False,
        "--timing-allow-fail",
        help="Exit 0 and write the FASM despite negative setup or hold slack",
    ),
    vopt: list[str] | None = typer.Option(
        None, "-o", "--vopt", help="Arch-specific options (key=value)"
    ),
    min_ii: int | None = typer.Option(
        None,
        "--min-ii",
        min=1,
        help="Initiation interval of the modulo schedule on a multi-context FABulous "
        "fabric; default max(ceil(cells / real BELs), 1)",
    ),
    packer_plugin: Path | None = typer.Option(
        None, "--packer-plugin", help="Packer plugin (.so/.dll or .py)"
    ),
    placer_plugin: Path | None = typer.Option(
        None, "--placer-plugin", help="Placer plugin"
    ),
    router_plugin: Path | None = typer.Option(
        None, "--router-plugin", help="Router plugin"
    ),
    constraints: Path | None = typer.Option(
        None, "--constraints", help="Region constraints JSON file"
    ),
    checkpoint: Path | None = typer.Option(
        None, "--checkpoint", help="Load reference checkpoint for incremental P&R"
    ),
    save_checkpoint: Path | None = typer.Option(
        None, "--save-checkpoint", help="Save checkpoint after P&R"
    ),
    script: Path | None = typer.Option(
        None, "--script", help="Run Python script with pre-loaded ctx"
    ),
) -> None:
    """Run the Rust FPGA place-and-route flow."""
    try:
        import eisenjoch
    except ImportError:
        typer.echo(
            "Error: eisenjoch module not found. Install with: pip install eisenjoch",
            err=True,
        )
        raise typer.Exit(1)

    if chipdb is None and device is None:
        typer.echo("Error: Either --chipdb or --device must be specified", err=True)
        raise typer.Exit(1)

    if json is None and script is None:
        typer.echo("Error: Either --json or --script must be specified", err=True)
        raise typer.Exit(1)

    try:
        ctx_kwargs = {}
        if chipdb is not None:
            ctx_kwargs["chipdb"] = str(chipdb)
        if device is not None:
            ctx_kwargs["device"] = device
        ctx = eisenjoch.Context(**ctx_kwargs)
        if fasm is not None:
            ctx.require_fasm_names()
            if annotate_fasm:
                ctx.fasm_part(part)
    except EISENJOCH_ERRORS as e:
        typer.echo(f"Error creating context: {e}", err=True)
        raise typer.Exit(1)

    if script is not None:
        script_globals = {"ctx": ctx, "eisenjoch": eisenjoch}
        try:
            exec(script.read_text(), script_globals)  # noqa: S102 - the --script mode
        except Exception as e:  # noqa: BLE001 - any failure of the user script
            typer.echo(f"Script error: {e}", err=True)
            raise typer.Exit(1)
        return

    if freq is not None and sdc is not None:
        typer.echo(
            "Error: --freq and --sdc both define clocks; put create_clock in the SDC",
            err=True,
        )
        raise typer.Exit(1)
    if router == Router.NATIVE_ROUTER2 and native_router2 is None:
        typer.echo(
            "Error: --router native-router2 requires --native-router2 PATH", err=True
        )
        raise typer.Exit(1)
    if native_router2 is not None and router != Router.NATIVE_ROUTER2:
        typer.echo("Error: --native-router2 requires --router native-router2", err=True)
        raise typer.Exit(1)
    if annotate_fasm and fasm is None:
        typer.echo("Error: --annotate-fasm requires --fasm PATH", err=True)
        raise typer.Exit(1)
    if part is not None and not annotate_fasm:
        typer.echo("Error: --part requires --annotate-fasm", err=True)
        raise typer.Exit(1)
    if timing_driven and router != Router.NROUTE:
        typer.echo(
            f"Error: router {router} is not timing-driven; pass --router nroute "
            "or --no-timing-driven",
            err=True,
        )
        raise typer.Exit(1)
    timed = timing_driven or report is not None or freq is not None or sdc is not None

    if json is not None:
        try:
            ctx.load_design(str(json))
        except EISENJOCH_ERRORS as e:
            typer.echo(f"Error loading design: {e}", err=True)
            raise typer.Exit(1)

    if verbose:
        typer.echo(
            f"Loaded design: {ctx.width}x{ctx.height} grid, {len(ctx.cells)} cells, {len(ctx.nets)} nets"
        )

    if pcf is not None:
        try:
            applied = ctx.apply_pcf(pcf=pcf.read_text())
        except EISENJOCH_ERRORS as e:
            typer.echo(f"Error loading PCF constraints: {e}", err=True)
            raise typer.Exit(1)
        if verbose:
            for line in applied:
                typer.echo(line)

    if clock_skew is not None:
        try:
            ctx.set_clock_skew(table=clock_skew.read_text())
        except EISENJOCH_ERRORS as e:
            typer.echo(f"Error loading the clock skew table: {e}", err=True)
            raise typer.Exit(1)

    if constraints is not None:
        import json as json_mod

        try:
            constraint_data = json_mod.loads(constraints.read_text())
            for region_def in constraint_data.get("regions", []):
                rects = [
                    [r["x0"], r["y0"], r["x1"], r["y1"]] for r in region_def["rects"]
                ]
                region_idx = ctx.add_region(region_def["name"], rects)
                for cell_name in region_def.get("cells", []):
                    ctx.constrain_cell_to_region(cell_name, region_idx)
            if verbose:
                typer.echo(
                    f"Loaded {len(constraint_data.get('regions', []))} region constraints"
                )
        except (*EISENJOCH_ERRORS, KeyError, TypeError) as e:
            typer.echo(f"Error loading constraints: {e}", err=True)
            if not force:
                raise typer.Exit(1)

    if checkpoint is not None:
        try:
            ctx.load_checkpoint(str(checkpoint))
            if verbose:
                typer.echo("Loaded checkpoint for incremental P&R")
        except EISENJOCH_ERRORS as e:
            typer.echo(f"Error loading checkpoint: {e}", err=True)
            if not force:
                raise typer.Exit(1)

    try:
        if verbose:
            typer.echo("Running packer...")
        ctx.pack(min_ii=min_ii)
    except EISENJOCH_ERRORS as e:
        typer.echo(f"Packer error: {e}", err=True)
        raise typer.Exit(1)

    if timed and sdc is None:
        target_mhz = freq if freq is not None else NEXTPNR_DEFAULT_TARGET_MHZ
        try:
            clocks = ctx.constrain_clocks(freq_mhz=target_mhz)
        except EISENJOCH_ERRORS as e:
            typer.echo(f"Error constraining clocks: {e}", err=True)
            raise typer.Exit(1)
        if timing_driven and not clocks:
            typer.echo(
                "Error: no net drives a register clock pin, so timing-driven P&R "
                "has no clock; check that the chipdb has cell timing, or pass "
                "--no-timing-driven",
                err=True,
            )
            raise typer.Exit(1)
        if verbose:
            typer.echo(
                f"Clocks {', '.join(clocks) or 'none'}, each without a constraint "
                f"now at {target_mhz} MHz"
            )

    if sdc is not None:
        try:
            ctx.apply_sdc(sdc=sdc.read_text())
        except EISENJOCH_ERRORS as e:
            typer.echo(f"Error loading SDC constraints: {e}", err=True)
            raise typer.Exit(1)
        if verbose:
            typer.echo(f"Loaded SDC constraints from {sdc}")

    if snapshot_dir is not None:
        snapshot_dir.mkdir(parents=True, exist_ok=True)

    def snapshot(stage: str) -> None:
        if snapshot_dir is None:
            return
        target = write_snapshot(ctx, directory=snapshot_dir, stage=stage)
        if verbose:
            typer.echo(f"Wrote snapshot {target}")

    try:
        if verbose:
            typer.echo(f"Running placer ({placer})...")
        ctx.place(eisenjoch.PlaceOptions(placer=placer, seed=seed))
        snapshot("1-placed")

        if verbose:
            typer.echo(f"Running refinement (timing-driven: {timing_driven})...")
        ctx.refine(
            timing_driven=timing_driven,
            crit_norm="wns_relaxed",
            delay_model="exact_search",
        )
        snapshot("2-refined")

        if timing_driven:
            if verbose:
                typer.echo("Optimising the placed design...")
            typer.echo(f"Physical optimisation: {ctx.phys_opt()}")

        if verbose:
            typer.echo(f"Running router ({router})...")
        ctx.route(
            router=router,
            timing_driven=timing_driven,
            native_binary=str(native_router2) if native_router2 is not None else None,
            seed=seed,
        )
        if route_refine_passes:
            delays = ctx.refine_routed_timing(route_refine_passes)
            typer.echo(
                f"Modeled route timing: {delays[0] / 1000:.3f} ns → {delays[-1] / 1000:.3f} ns"
            )
        if break_config_loops is not None:
            breaks = break_loops(
                ctx,
                load_fabric(
                    break_config_loops / "pips.txt",
                    break_config_loops / "bel.v2.txt",
                    break_config_loops / "bitStreamSpec.csv",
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
        snapshot("3-routed")
    except EISENJOCH_ERRORS as e:
        typer.echo(f"P&R error: {e}", err=True)
        if not force:
            raise typer.Exit(1)

    if save_checkpoint is not None:
        try:
            ctx.save_checkpoint(str(save_checkpoint))
            if verbose:
                typer.echo(f"Saved checkpoint to {save_checkpoint}")
        except EISENJOCH_ERRORS as e:
            typer.echo(f"Error saving checkpoint: {e}", err=True)

    timing = None
    if timed:
        try:
            timing = ctx.timing_report(stage="routed")
        except EISENJOCH_ERRORS as e:
            typer.echo(f"Timing analysis error: {e}", err=True)
            raise typer.Exit(1)
        typer.echo(str(timing))

    if report is not None and timing is not None:
        report.write_text(timing.nextpnr_json)

    if write is not None:
        try:
            write.write_text(ctx.routed_json())
        except EISENJOCH_ERRORS as e:
            typer.echo(f"Error writing routed JSON: {e}", err=True)
            raise typer.Exit(1)
        if verbose:
            typer.echo(f"Wrote routed JSON to {write}")

    if sdf is not None:
        from eisenjoch.sdf_export import write_sdf

        try:
            write_sdf(ctx.routed_back_annotation(), sdf)
        except EISENJOCH_ERRORS as e:
            typer.echo(f"Error writing SDF: {e}", err=True)
            raise typer.Exit(1)
        if verbose:
            typer.echo(f"Wrote SDF to {sdf}")

    failures = [] if timing is None else timing_failures(timing)
    for failure in failures:
        typer.echo(f"Timing check failed: {failure}", err=True)
    if failures and not timing_allow_fail:
        typer.echo(
            "Error: timing constraints not met, so no FASM is written; "
            "pass --timing-allow-fail to accept",
            err=True,
        )
        raise typer.Exit(1)

    if fasm is not None:
        try:
            fasm.write_text(
                ctx.annotated_fasm_text(part) if annotate_fasm else ctx.fasm_text()
            )
        except EISENJOCH_ERRORS as e:
            typer.echo(f"Error writing FASM: {e}", err=True)
            raise typer.Exit(1)
        if verbose:
            typer.echo(f"Wrote FASM to {fasm}")

    if verbose:
        typer.echo("Done.")


def write_snapshot(ctx: Context, *, directory: Path, stage: str) -> Path:
    """Write `<stage>.json` by rename, so a reader never sees a partial file."""
    target = directory / f"{stage}.json"
    partial = directory / f".{stage}.json.partial"
    partial.write_text(ctx.routed_json())
    partial.replace(target)
    return target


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
