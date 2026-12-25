"""Locks the IO cells of a design to IO BELs of the synthetic fabric before placement."""

from itertools import product
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from collections.abc import Iterable, Iterator, Sequence

    from eisenjoch import Context

type IoBel = tuple[int, int, str]

IO_CELL_PREFIX = "$io$"
IO_BELS = ("IO0", "IO1")
CLOCK_PADS: tuple[IoBel, ...] = ((1, 0, "IO0"), (2, 0, "IO1"))
"""Pads at the start of the clock ladders: GCLK0_OUT of (1, 0) and GCLK1_OUT of (2, 0)."""


def is_clock(name: str) -> bool:
    lower = name.lower()
    return "clk" in lower or "clock" in lower


def io_cells(ctx: Context) -> list[str]:
    return [cell for cell in ctx.cells if cell.startswith(IO_CELL_PREFIX)]


def perimeter_bels(width: int, height: int) -> Iterator[IoBel]:
    for x, bel in product(range(1, width - 1), IO_BELS):
        yield x, 0, bel
    for y, bel in product(range(1, height - 1), IO_BELS):
        yield 0, y, bel
        yield width - 1, y, bel
    for x, bel in product(range(1, width - 1), IO_BELS):
        yield x, height - 1, bel


def try_lock(ctx: Context, cell: str, bel: IoBel) -> bool:
    """False when the tile has no such BEL or another cell holds it."""
    x, y, bel_name = bel
    try:
        ctx.place_cell(cell, x=x, y=y, bel_name=bel_name)
    except ValueError, RuntimeError:
        return False
    return True


def lock_to_clock_pads(ctx: Context, clocks: list[str]) -> list[str]:
    """Return the clock cells that did not get a clock pad."""
    locked = {
        cell
        for cell, pad in zip(clocks, CLOCK_PADS, strict=False)
        if try_lock(ctx, cell, pad)
    }
    return [cell for cell in clocks if cell not in locked]


def lock_to_perimeter(
    ctx: Context, cells: Iterable[str], *, reserved: Sequence[IoBel] = ()
) -> list[str]:
    """Take the free perimeter BELs in ring order and return the cells left over."""
    ring = perimeter_bels(ctx.width, ctx.height)
    bels = (bel for bel in ring if bel not in reserved)
    return [cell for cell in cells if not any(try_lock(ctx, cell, bel) for bel in bels)]


def lock_all_ios(ctx: Context) -> list[str]:
    """Clocks take the clock pads first. Returns the IO cells left over."""
    cells = io_cells(ctx)
    clocks = [cell for cell in cells if is_clock(cell)]
    others = [cell for cell in cells if not is_clock(cell)]
    return lock_to_perimeter(
        ctx,
        others + lock_to_clock_pads(ctx, clocks),
        reserved=CLOCK_PADS[: len(clocks)],
    )
