"""The options that several command lines take."""

from pathlib import Path
from typing import Annotated

import typer

from eisenjoch.place_options import Placer, Router

ChipDb = Annotated[
    Path, typer.Option(exists=True, dir_okay=False, help="ChipDB binary path")
]
PlacerChoice = Annotated[Placer, typer.Option("--placer", help="Placer algorithm")]
RouterChoice = Annotated[Router, typer.Option("--router", help="Router algorithm")]
NativeRouter2 = Annotated[
    Path | None,
    typer.Option(help="Path to a Python-enabled nextpnr-generic executable"),
]
Seed = Annotated[int, typer.Option(help="Random seed")]
Frequency = Annotated[
    float | None,
    typer.Option(
        "--freq",
        help="Clock frequency (MHz) for every register clock net; without it and "
        "without --sdc, nextpnr's default target of 12 MHz",
    ),
]
Sdc = Annotated[Path | None, typer.Option(help="SDC constraints file")]
Pcf = Annotated[
    Path | None,
    typer.Option(help="FABulous physical constraints file, applied before packing"),
]
Package = Annotated[
    str | None,
    typer.Option(
        help="Package of the part, whose bonded pads the IO cells take; needed where the "
        "chipdb has several"
    ),
]
ClockSkew = Annotated[
    Path | None,
    typer.Option(
        help="Clock skew table of the part (JSON); without it every clock is ideal"
    ),
]
Regions = Annotated[
    Path | None, typer.Option("--constraints", help="Region constraints JSON file")
]
Checkpoint = Annotated[
    Path | None,
    typer.Option("--checkpoint", help="Load reference checkpoint for incremental P&R"),
]
MinIi = Annotated[
    int | None,
    typer.Option(
        min=1,
        help="Initiation interval of the modulo schedule on a multi-context FABulous "
        "fabric; default max(ceil(cells / real BELs), 1)",
    ),
]
Report = Annotated[Path | None, typer.Option(help="Timing/utilization report (JSON)")]
Sdf = Annotated[Path | None, typer.Option(help="Write routed delays as SDF 3.0")]
Fasm = Annotated[
    Path | None,
    typer.Option(
        help="Write the configured features as FASM, named by the FASM section of the chipdb"
    ),
]
AnnotateFasm = Annotated[
    bool,
    typer.Option(
        "--annotate-fasm",
        help="Name the part, the site of each cell and the net of each route in the FASM",
    ),
]
Part = Annotated[
    str | None,
    typer.Option(
        help="Part that the annotated FASM names, for a chipdb of several parts"
    ),
]
BreakConfigLoops = Annotated[
    Path | None,
    typer.Option(
        exists=True,
        file_okay=False,
        help="FABulous .FABulous directory with pips.txt, bel.v2.txt and bitStreamSpec.csv; "
        "after routing, route GND onto each loop that unset config latches close",
    ),
]
TimingDriven = Annotated[
    bool, typer.Option(help="Timing-driven refinement and routing (nroute only)")
]
TimingAllowFail = Annotated[
    bool,
    typer.Option(
        "--timing-allow-fail",
        help="Exit 0 and write the FASM despite negative setup or hold slack",
    ),
]
Verbose = Annotated[bool, typer.Option("-v", "--verbose", help="Verbose output")]
Force = Annotated[bool, typer.Option("--force", help="Force continue on errors")]
