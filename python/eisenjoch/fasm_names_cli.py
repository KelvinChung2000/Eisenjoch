"""Command line that adds a file of FASM names to a chip database."""

import sys
from pathlib import Path
from typing import Annotated

import typer
from loguru import logger

from eisenjoch.chipdb import DeviceDatabaseError, add_fasm_names_file

app = typer.Typer(add_completion=False)


@app.command()
def add(
    chipdb: Annotated[
        Path,
        typer.Option(exists=True, dir_okay=False, help="Chip database without names"),
    ],
    names: Annotated[
        Path,
        typer.Option(
            exists=True, dir_okay=False, help="Names file of the same export (JSON)"
        ),
    ],
    output: Annotated[
        Path, typer.Option(dir_okay=False, help="Chip database with names to write")
    ],
) -> None:
    """Add FASM names to a chip database, for `eisenjoch --fasm` and fasmpp."""
    logger.remove()
    logger.add(lambda message: sys.stderr.write(message), format="{level}: {message}")
    try:
        named = add_fasm_names_file(
            chipdb.read_bytes(), file=names.read_text(encoding="utf-8")
        )
    except DeviceDatabaseError as error:
        logger.error("{}", error)
        raise typer.Exit(code=1) from error
    output.write_bytes(named)
    logger.info("Wrote {}", output)


if __name__ == "__main__":
    app()
