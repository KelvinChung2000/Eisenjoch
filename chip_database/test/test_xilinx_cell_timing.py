from typing import TYPE_CHECKING

import pytest
from himbaechel_dbgen.chip import ClockEdge
from sdf_toolkit.core import EntryType

from chip_database.xc7_cell_timing import (
    Corners,
    SdfCell,
    SdfLibrary,
    UnmappedTimingError,
)
from chip_database.xilinx_cell_timing import (
    BelArc,
    Pins,
    SdfImport,
    TimingVariant,
    variant_arcs,
)

if TYPE_CHECKING:
    from pathlib import Path

SDF = """
(DELAYFILE
    (SDFVERSION "3.0")
    (TIMESCALE 1ns)
    (CELL
        (CELLTYPE "RAM")
        (INSTANCE RAM)
        (DELAY (ABSOLUTE (IOPATH CLK DO (0.5::0.6)(1.0::2.0))))
        (TIMINGCHECK
            (HOLD ADDR (posedge CLK) (-0.3::0.1))
            (SETUP ADDR (posedge CLK) (0.4::0.2))
        )
    )
    (CELL
        (CELLTYPE "RAM_REG")
        (INSTANCE RAM)
        (DELAY (ABSOLUTE (IOPATH CLK DO (0.2::0.3)(0.7::0.8))))
    )
)
"""
PINS: Pins = {"CLK": ("CLK",), "ADDR": ("ADDR",), "DO": ("DO",)}
BEL_PINS = ("CLK", "ADDR0", "ADDR1", "DO", "DOP0")


@pytest.fixture
def library(tmp_path: Path) -> SdfLibrary:
    (tmp_path / "BRAM.sdf").write_text(SDF)
    return SdfLibrary(tmp_path)


def variant(*imports: SdfImport) -> TimingVariant:
    return TimingVariant(
        name="RAM", bel_type="RAM", imports=imports, edge=ClockEdge.RISING
    )


def imported(
    cell_type: str,
    pins: Pins = PINS,
    dropped: frozenset[str] = frozenset(),
) -> SdfImport:
    cell = SdfCell(sdf_file="BRAM", cell_type=cell_type, instance="RAM")
    return SdfImport(cells=(cell,), pins=pins, dropped=dropped)


def arc(kind: EntryType, to_pin: str) -> BelArc:
    return BelArc(kind=kind, from_pin="CLK", to_pin=to_pin, clocked=True)


@pytest.mark.parametrize(
    ("imports", "expected", "corners"),
    [
        pytest.param(
            (imported("RAM"),),
            arc(EntryType.IOPATH, "DO"),
            Corners(fast_min=500, fast_max=600, slow_min=1000, slow_max=2000),
            id="clock to output",
        ),
        pytest.param(
            (imported("RAM"), imported("RAM_REG")),
            arc(EntryType.IOPATH, "DO"),
            Corners(fast_min=200, fast_max=600, slow_min=700, slow_max=2000),
            id="bounds of two SDF cells",
        ),
        pytest.param(
            (imported("RAM"),),
            arc(EntryType.SETUP, "ADDR1"),
            Corners(fast_min=200, fast_max=400, slow_min=200, slow_max=400),
            id="setup of a bus bit with its bounds in reverse",
        ),
    ],
)
def test_a_variant_has_the_values_of_its_sdf_cells(
    library: SdfLibrary,
    imports: tuple[SdfImport, ...],
    expected: BelArc,
    corners: Corners,
) -> None:
    assert variant_arcs(variant(*imports), library, BEL_PINS)[expected] == corners


@pytest.mark.parametrize(
    ("source", "message"),
    [
        (imported("RAM", pins={"CLK": ("CLK",), "DO": ("DO",)}), "ADDR"),
        (imported("RAM", pins=PINS | {"ADDR": ("ADDRESS",)}), "ADDRESS"),
    ],
)
def test_a_timed_sdf_pin_without_a_bel_pin_is_an_error(
    library: SdfLibrary, source: SdfImport, message: str
) -> None:
    with pytest.raises(UnmappedTimingError, match=message):
        variant_arcs(variant(source), library, BEL_PINS)


def test_a_dropped_pin_has_no_arc(library: SdfLibrary) -> None:
    source = imported("RAM", dropped=frozenset({"ADDR"}))
    arcs = variant_arcs(variant(source), library, BEL_PINS)
    assert arcs.keys() == {arc(EntryType.IOPATH, "DO")}
