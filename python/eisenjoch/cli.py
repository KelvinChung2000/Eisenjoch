"""The `eisenjoch` command: the whole P&R flow, and each stage as a subcommand."""

import sys
from pathlib import Path  # noqa: TC003
from typing import TYPE_CHECKING, Annotated

try:
    import typer
    from click.core import ParameterSource
except ImportError:
    sys.exit("Error: typer is required for the CLI. Run with `uv run --extra cli`.")

import eisenjoch
from eisenjoch import cli_options as options
from eisenjoch.cli_flow import (
    Constraints,
    Results,
    Say,
    check_router,
    load_and_pack,
    open_context,
    place,
    reject,
    reporting,
    required,
    route,
    snapshots,
)
from eisenjoch.place_options import PlaceOptions, Placer, Router
from eisenjoch.stages_cli import place_command, route_command
from eisenjoch.synth_cli import costs_command, synth_command

if TYPE_CHECKING:
    from eisenjoch import Context

app = typer.Typer(
    name="eisenjoch",
    help="Synthesis and P&R for FPGAs with Himbächel chip databases",
    add_completion=False,
)
app.command("synth")(synth_command)
app.command("costs")(costs_command)
app.command("place")(place_command)
app.command("route")(route_command)


@app.callback(invoke_without_command=True)
def main(  # noqa: PLR0913
    context: typer.Context,
    *,
    device: Annotated[str | None, typer.Option(help="Target device name")] = None,
    chipdb: Annotated[Path | None, typer.Option(help="ChipDB binary path")] = None,
    netlist: Annotated[
        Path | None, typer.Option("--json", help="Input Yosys JSON netlist")
    ] = None,
    placer: options.PlacerChoice = Placer.HEAP,
    router: options.RouterChoice = Router.NROUTE,
    native_router2: options.NativeRouter2 = None,
    route_refine_passes: Annotated[
        int,
        typer.Option(
            min=0,
            help="Post-route delay refinement passes for combinational designs between IOB pads",
        ),
    ] = 0,
    seed: options.Seed = 1,
    freq: options.Frequency = None,
    sdc: options.Sdc = None,
    pcf: options.Pcf = None,
    clock_skew: options.ClockSkew = None,
    report: options.Report = None,
    write: Annotated[
        Path | None, typer.Option(help="Write the routed design as nextpnr JSON")
    ] = None,
    snapshot_dir: Annotated[
        Path | None,
        typer.Option(
            help="Write the design as nextpnr JSON after placement, refinement and routing"
        ),
    ] = None,
    sdf: options.Sdf = None,
    fasm: options.Fasm = None,
    annotate_fasm: options.AnnotateFasm = False,
    part: options.Part = None,
    break_config_loops: options.BreakConfigLoops = None,
    verbose: options.Verbose = False,
    force: options.Force = False,
    timing_driven: options.TimingDriven = True,
    timing_allow_fail: options.TimingAllowFail = False,
    min_ii: options.MinIi = None,
    regions: options.Regions = None,
    checkpoint: options.Checkpoint = None,
    save_checkpoint: Annotated[
        Path | None, typer.Option(help="Save checkpoint after P&R")
    ] = None,
    script: Annotated[
        Path | None, typer.Option(help="Run Python script with pre-loaded ctx")
    ] = None,
) -> None:
    """Pack, place and route a netlist, or run one stage of the flow."""
    if context.invoked_subcommand is not None:
        reject_options_before(context, context.invoked_subcommand)
        return
    say: Say = typer.echo if verbose else lambda _: None
    reject(
        "Either --chipdb or --device must be specified",
        when=chipdb is None and device is None,
    )
    results = Results(
        report=report,
        routed=write,
        sdf=sdf,
        fasm=fasm,
        annotate_fasm=annotate_fasm,
        part=part,
        timing_allow_fail=timing_allow_fail,
    )
    ctx = open_context(chipdb=chipdb, device=device)
    results.prepare_names(ctx)
    if script is not None:
        run_script(ctx, script)
        return
    design = required(netlist, "Either --json or --script must be specified")
    constraints = Constraints(
        pcf=pcf,
        clock_skew=clock_skew,
        regions=regions,
        checkpoint=checkpoint,
        sdc=sdc,
        freq_mhz=freq,
    )
    constraints.check()
    check_router(router, native_router2=native_router2, timing_driven=timing_driven)
    results.check()
    timed = timing_driven or report is not None or constraints.define_clocks
    load_and_pack(
        ctx,
        design,
        constraints,
        min_ii=min_ii,
        timed=timed,
        timing_driven=timing_driven,
        force=force,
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
        route(
            ctx,
            router,
            native_router2=native_router2,
            timing_driven=timing_driven,
            seed=seed,
            break_config_loops=break_config_loops,
            refine_passes=route_refine_passes,
            say=say,
        )
        snapshot("3-routed")
    if save_checkpoint is not None:
        with reporting("Error saving checkpoint"):
            ctx.save_checkpoint(str(save_checkpoint))
            say(f"Saved checkpoint to {save_checkpoint}")
    results.write(ctx, timed=timed, say=say)
    say("Done.")


def reject_options_before(context: typer.Context, subcommand: str) -> None:
    given = [
        name
        for name in context.params
        if context.get_parameter_source(name) is not ParameterSource.DEFAULT
    ]
    reject(
        f"{', '.join(given)} stands before `{subcommand}` and has no effect there; "
        f"put the options of the stage after `{subcommand}`",
        when=bool(given),
    )


def run_script(ctx: Context, script: Path) -> None:
    try:
        exec(script.read_text(), {"ctx": ctx, "eisenjoch": eisenjoch})  # noqa: S102
    except Exception as error:
        typer.echo(f"Script error: {error}", err=True)
        raise typer.Exit(1) from error


def cli() -> None:
    """Entry point for console_scripts."""
    app()


if __name__ == "__main__":
    cli()
