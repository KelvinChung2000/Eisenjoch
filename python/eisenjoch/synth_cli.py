"""Verilog synthesis, and the cost file of a technology that it needs."""

from pathlib import Path
from typing import Annotated

import typer

from eisenjoch import WORD_LEVEL_PASSES, measure_costs, synthesise
from eisenjoch import cli_options as options
from eisenjoch.cli_flow import export, reject, reporting

COST_FILE = "costs.json"

Circt = Annotated[
    Path,
    typer.Option(
        envvar="CIRCT_ROOT",
        exists=True,
        file_okay=False,
        help="Directory of an unpacked CIRCT release",
    ),
]
Technology = Annotated[
    Path,
    typer.Option(
        exists=True,
        file_okay=False,
        help="Directory with the technology.toml of the device family",
    ),
]


def synth_command(  # noqa: PLR0913
    sources: Annotated[
        list[Path], typer.Argument(exists=True, dir_okay=False, help="Verilog files")
    ],
    *,
    top: Annotated[str, typer.Option(help="Top module")],
    technology: Technology,
    chipdb: options.ChipDb,
    circt: Circt,
    output: Annotated[
        Path, typer.Option("-o", "--output", help="Mapped design as nextpnr JSON")
    ],
    costs: Annotated[
        Path | None,
        typer.Option(
            help=f"File that `eisenjoch costs` wrote; default {COST_FILE} in the technology"
        ),
    ] = None,
    word_level: Annotated[
        bool, typer.Option("--word-level", help="Stop before the mapping to cells")
    ] = False,
    library_cells: Annotated[
        bool,
        typer.Option(
            "--library-cells",
            help="Keep the library cells, which nextpnr and simulation models take, "
            "in the place of the BELs that `eisenjoch place` takes",
        ),
    ] = False,
    passes: Annotated[
        str | None, typer.Option(help="Pass pipeline in the place of the usual one")
    ] = None,
    verilog: Annotated[
        bool, typer.Option("--verilog", help="Write Verilog instead of JSON")
    ] = False,
) -> None:
    """Synthesise Verilog to the cells of a technology."""
    reject(
        "--word-level and --passes both choose the passes; give one",
        when=word_level and passes is not None,
    )
    reject(
        "--word-level gives no cells, and the JSON netlist needs them; add --verilog",
        when=word_level and not verilog,
    )
    reject(
        "--library-cells changes the usual passes; remove it, --word-level or --passes",
        when=library_cells and (word_level or passes is not None),
    )
    with reporting("Synthesis error"):
        design, notes = synthesise(
            sources,
            top=top,
            circt=circt,
            technology=technology,
            chipdb=chipdb,
            costs=technology / COST_FILE if costs is None else costs,
            passes=WORD_LEVEL_PASSES if word_level else passes,
            library_cells=library_cells,
            verilog=verilog,
        )
    typer.echo(notes, nl=False, err=True)
    export(output, lambda: design, what="design", say=lambda _: None)


def costs_command(
    *,
    technology: Technology,
    chipdb: options.ChipDb,
    circt: Circt,
    output: Annotated[
        Path | None,
        typer.Option(
            "-o", "--output", help=f"Cost file; default {COST_FILE} in the technology"
        ),
    ] = None,
) -> None:
    """Measure what operators cost with the cells of a technology."""
    target = technology / COST_FILE if output is None else output
    with reporting("Error measuring the costs"):
        text = measure_costs(circt=circt, technology=technology, chipdb=chipdb)
    export(target, lambda: text, what="costs", say=typer.echo)


def synth_cli() -> None:
    """Entry point of `eisenjoch-synth`."""
    typer.run(synth_command)


def costs_cli() -> None:
    """Entry point of `eisenjoch-costs`."""
    typer.run(costs_command)
