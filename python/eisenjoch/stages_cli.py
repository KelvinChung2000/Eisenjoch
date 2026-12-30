"""The placement and the routing as commands of their own.

`place` writes the placed design, and `route` continues from that file.
"""

from pathlib import Path  # noqa: TC003
from typing import Annotated

import typer

from eisenjoch import Context
from eisenjoch import cli_options as options
from eisenjoch.cli_flow import (
    Constraints,
    Results,
    Say,
    check_router,
    export_netlist,
    load_and_pack,
    open_context,
    place,
    reporting,
    route,
    set_clock_skew,
)
from eisenjoch.place_options import PlaceOptions, Placer, Router


def place_command(  # noqa: PLR0913
    netlist: Annotated[
        Path,
        typer.Argument(
            exists=True, dir_okay=False, help="Mapped netlist, .json or .mlir"
        ),
    ],
    *,
    chipdb: options.ChipDb,
    output: Annotated[
        Path,
        typer.Option(
            "-o",
            "--output",
            help="Placed design, as nextpnr JSON or as the pnr dialect in a .mlir file",
        ),
    ],
    placer: options.PlacerChoice = Placer.HEAP,
    seed: options.Seed = 1,
    freq: options.Frequency = None,
    sdc: options.Sdc = None,
    pcf: options.Pcf = None,
    clock_skew: options.ClockSkew = None,
    package: options.Package = None,
    regions: options.Regions = None,
    checkpoint: options.Checkpoint = None,
    min_ii: options.MinIi = None,
    timing_driven: options.TimingDriven = True,
    verbose: options.Verbose = False,
) -> None:
    """Pack and place a mapped netlist."""
    say: Say = typer.echo if verbose else lambda _: None
    constraints = Constraints(
        pcf=pcf,
        clock_skew=clock_skew,
        regions=regions,
        checkpoint=checkpoint,
        sdc=sdc,
        freq_mhz=freq,
    )
    constraints.check()
    ctx = open_context(chipdb=chipdb, package=package)
    load_and_pack(
        ctx,
        netlist,
        constraints,
        min_ii=min_ii,
        timed=timing_driven or constraints.define_clocks,
        timing_driven=timing_driven,
        force=False,
        say=say,
    )
    with reporting("Placer error"):
        place(
            ctx,
            PlaceOptions(placer=placer, seed=seed),
            timing_driven=timing_driven,
            snapshot=lambda _: None,
            say=say,
        )
    export_netlist(ctx, output, what="placed design", say=say)


def route_command(  # noqa: PLR0913
    placed: Annotated[
        Path,
        typer.Argument(
            exists=True, dir_okay=False, help="Design that `eisenjoch place` wrote"
        ),
    ],
    *,
    chipdb: options.ChipDb,
    output: Annotated[
        Path | None,
        typer.Option("-o", "--output", help="Routed design, .json or .mlir"),
    ] = None,
    router: options.RouterChoice = Router.NROUTE,
    native_router2: options.NativeRouter2 = None,
    seed: options.Seed = 1,
    clock_skew: options.ClockSkew = None,
    report: options.Report = None,
    sdf: options.Sdf = None,
    fasm: options.Fasm = None,
    annotate_fasm: options.AnnotateFasm = False,
    part: options.Part = None,
    break_config_loops: options.BreakConfigLoops = None,
    timing_driven: options.TimingDriven = True,
    timing_allow_fail: options.TimingAllowFail = False,
    verbose: options.Verbose = False,
) -> None:
    """Route a placed design and write its results."""
    say: Say = typer.echo if verbose else lambda _: None
    results = Results(
        report=report,
        routed=output,
        sdf=sdf,
        fasm=fasm,
        annotate_fasm=annotate_fasm,
        part=part,
        timing_allow_fail=timing_allow_fail,
    )
    results.check()
    check_router(router, native_router2=native_router2, timing_driven=timing_driven)
    with reporting("Error opening the placed design"):
        ctx = Context.reopen(chipdb=chipdb, netlist=placed)
    results.prepare_names(ctx)
    set_clock_skew(ctx, clock_skew)
    with reporting("Router error"):
        route(
            ctx,
            router,
            native_router2=native_router2,
            timing_driven=timing_driven,
            seed=seed,
            break_config_loops=break_config_loops,
            say=say,
        )
    results.write(ctx, timed=timing_driven or report is not None, say=say)


def place_cli() -> None:
    """Entry point of `eisenjoch-place`."""
    typer.run(place_command)


def route_cli() -> None:
    """Entry point of `eisenjoch-route`."""
    typer.run(route_command)
