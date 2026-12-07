"""Command line for the FABulous configuration loop check in `eisenjoch.config_loops`."""

import sys
from pathlib import Path
from typing import Annotated

import typer
from loguru import logger

from eisenjoch.config_loops import (
    ConfigLoopError,
    describe,
    find_loops,
    load_fabric,
    parse_fasm,
    patch_loops,
    transient_loops,
    unmodelled_types,
)

app = typer.Typer(add_completion=False)


@app.command()
def check(
    pips: Annotated[
        Path,
        typer.Option(exists=True, dir_okay=False, help="FABulous .FABulous/pips.txt"),
    ],
    bels: Annotated[
        Path,
        typer.Option(exists=True, dir_okay=False, help="FABulous .FABulous/bel.v2.txt"),
    ],
    spec: Annotated[
        Path,
        typer.Option(exists=True, dir_okay=False, help="FABulous bitStreamSpec.csv"),
    ],
    fasm: Annotated[
        Path | None,
        typer.Option(
            exists=True,
            dir_okay=False,
            help="Design FASM; without it, a blank bitstream",
        ),
    ] = None,
    patch: Annotated[
        Path | None,
        typer.Option(
            help="Write FASM that breaks the loops on unused resources; append it to the design FASM"
        ),
    ] = None,
    previous: Annotated[
        Path | None,
        typer.Option(
            "--from",
            exists=True,
            dir_okay=False,
            help="FASM already in the latches; also check every frame-by-frame state on the way to the new one",
        ),
    ] = None,
    frame_bits: Annotated[
        int, typer.Option(min=1, help="FrameBitsPerRow of the fabric")
    ] = 32,
) -> None:
    """Report combinational loops a configured FABulous fabric closes at rest and while being reconfigured.

    Exits 1 when a loop remains: in the design itself, or after the patch when
    --patch is given, or part-way through the write when --from is given.
    """
    logger.remove()
    logger.add(
        lambda message: sys.stderr.write(message),
        level="INFO",
        format="{level}: {message}",
    )
    try:
        fabric = load_fabric(pips, bels, spec)
        design = parse_fasm(fasm.read_text() if fasm else "", fabric)
        old = parse_fasm(previous.read_text(), fabric) if previous else None
    except ConfigLoopError as error:
        logger.error("{}", error)
        raise typer.Exit(code=1) from error

    unmodelled = unmodelled_types(fabric)
    if unmodelled:
        logger.warning(
            "Taking every input of {} as combinational to every output.",
            ", ".join(unmodelled),
        )

    loops = find_loops(fabric, design.bits)
    typer.echo(f"{len(loops)} loop(s) at rest in {fasm or 'a blank bitstream'}")
    for loop in loops:
        typer.echo(f"  {describe(loop)}")

    final = design.bits
    remaining = loops
    if patch is not None:
        fix = patch_loops(fabric, design)
        patch.write_text(fix.fasm())
        final = parse_fasm((fasm.read_text() if fasm else "") + fix.fasm(), fabric).bits
        remaining = find_loops(fabric, final)
        typer.echo(
            f"Wrote {len(fix.features)} feature(s) to {patch}; {len(remaining)} loop(s) remain with it"
        )
        for loop in fix.unbroken:
            typer.echo(f"  no unused resource on {describe(loop)}")

    transients = []
    if old is not None:
        transients = transient_loops(fabric, old.bits, final, frame_bits)
        typer.echo(f"{len(transients)} loop(s) while writing over {previous}")
        for (column, frame), loop in transients:
            typer.echo(f"  column {column} frame {frame}: {describe(loop)}")

    if remaining or transients:
        raise typer.Exit(code=1)


if __name__ == "__main__":
    app()
