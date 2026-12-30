"""Cell timing of the xc7 chipdb BEL types from the prjxray Artix-7 SDF files."""

from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import TYPE_CHECKING

from sdf_toolkit import parse_sdf_file
from sdf_toolkit.core import (
    CellsDict,
    DelayValues,
    EdgeType,
    Entry,
    EntryType,
    Hold,
    Iopath,
    Recovery,
    Removal,
    Setup,
    Values,
)

if TYPE_CHECKING:
    from collections.abc import Iterable, Mapping
    from decimal import Decimal
    from pathlib import Path

SPEED_GRADE = "1"
PS_PER_NS = 1000
LUT_INPUTS = 6
SLICE_LETTERS = "ABCD"


class UnmappedTimingError(RuntimeError):
    pass


@dataclass(frozen=True)
class Corners:
    fast_min: int
    fast_max: int
    slow_min: int
    slow_max: int

    @classmethod
    def envelope(cls, values: Iterable[Corners]) -> Corners:
        values = list(values)
        return cls(
            fast_min=min(v.fast_min for v in values),
            fast_max=max(v.fast_max for v in values),
            slow_min=min(v.slow_min for v in values),
            slow_max=max(v.slow_max for v in values),
        )


@dataclass(frozen=True)
class SdfCell:
    sdf_file: str
    cell_type: str
    instance: str


@dataclass(frozen=True)
class SdfEntry:
    kind: EntryType
    from_pin: str
    to_pin: str


class ArcKind(Enum):
    COMBINATIONAL = "combinational"
    CLOCK_TO_Q = "clock_to_q"
    SETUP_HOLD = "setup_hold"


@dataclass(frozen=True)
class ArcSpec:
    kind: ArcKind
    bel_from: str
    bel_to: str
    sdf_from: str
    sdf_to: str
    cells: tuple[SdfCell, ...]

    def entries(self) -> tuple[SdfEntry, ...]:
        match self.kind:
            case ArcKind.COMBINATIONAL | ArcKind.CLOCK_TO_Q:
                return (
                    SdfEntry(
                        kind=EntryType.IOPATH,
                        from_pin=self.sdf_from,
                        to_pin=self.sdf_to,
                    ),
                )
            case ArcKind.SETUP_HOLD:
                return (
                    SdfEntry(
                        kind=EntryType.SETUP, from_pin=self.sdf_from, to_pin=self.sdf_to
                    ),
                    SdfEntry(
                        kind=EntryType.HOLD, from_pin=self.sdf_from, to_pin=self.sdf_to
                    ),
                )


@dataclass(frozen=True)
class CombArc:
    from_pin: str
    to_pin: str
    delay: Corners


@dataclass(frozen=True)
class ClockToQArc:
    clock: str
    output: str
    delay: Corners


@dataclass(frozen=True)
class SetupHoldArc:
    clock: str
    input: str
    setup: Corners
    hold: Corners


CellArc = CombArc | ClockToQArc | SetupHoldArc


def slice_cells(cell_types: Mapping[str, str], instance: str) -> tuple[SdfCell, ...]:
    return tuple(
        SdfCell(
            sdf_file=sdf_file,
            cell_type=cell_type,
            instance=instance.format(site=sdf_file.upper()),
        )
        for sdf_file, cell_type in cell_types.items()
    )


def lut_cells() -> tuple[SdfCell, ...]:
    cell_types = {"slicel": "LUT6", "slicem": "LUT_OR_MEM6LRAM"}
    return tuple(
        cell
        for letter in SLICE_LETTERS
        for cell in slice_cells(cell_types, f"{{site}}/{letter}6LUT")
    )


def ff_cells() -> tuple[SdfCell, ...]:
    return tuple(
        cell
        for cell_type in ("REG_INIT_FF", "FF_INIT")
        for cell in slice_cells({"slicel": cell_type, "slicem": cell_type}, "{site}")
    )


def bufg_cells() -> tuple[SdfCell, ...]:
    return tuple(
        SdfCell(sdf_file=sdf_file, cell_type="BUFGCTRL", instance="BUFGCTRL")
        for sdf_file in ("CLK_BUFG_BOT_R", "CLK_BUFG_TOP_R")
    )


BEL_ARCS: dict[str, tuple[ArcSpec, ...]] = {
    "LUT6": tuple(
        ArcSpec(
            kind=ArcKind.COMBINATIONAL,
            bel_from=f"I[{j}]",
            bel_to="F",
            sdf_from=f"A{j + 1}",
            sdf_to="O6",
            cells=lut_cells(),
        )
        for j in range(LUT_INPUTS)
    ),
    "DFF": (
        ArcSpec(
            kind=ArcKind.CLOCK_TO_Q,
            bel_from="CLK",
            bel_to="Q",
            sdf_from="CLK",
            sdf_to="Q",
            cells=ff_cells(),
        ),
        ArcSpec(
            kind=ArcKind.SETUP_HOLD,
            bel_from="CLK",
            bel_to="D",
            sdf_from="CLK",
            sdf_to="DIN",
            cells=ff_cells(),
        ),
    ),
    "BUFG": (
        ArcSpec(
            kind=ArcKind.COMBINATIONAL,
            bel_from="I",
            bel_to="O",
            sdf_from="I",
            sdf_to="O",
            cells=bufg_cells(),
        ),
    ),
}

DROPPED_ENTRIES: dict[str, frozenset[SdfEntry]] = {
    "LUT6": frozenset(),
    "LUT_OR_MEM6LRAM": frozenset(
        {
            SdfEntry(kind=EntryType.IOPATH, from_pin="CLK", to_pin="O6"),
            *(
                SdfEntry(kind=kind, from_pin="CLK", to_pin=pin)
                for kind in (EntryType.SETUP, EntryType.HOLD)
                for pin in ("DI1", "DI2")
            ),
        }
    ),
    "REG_INIT_FF": frozenset(
        SdfEntry(kind=kind, from_pin="CLK", to_pin="CE")
        for kind in (EntryType.SETUP, EntryType.HOLD)
    ),
    "FF_INIT": frozenset(
        SdfEntry(kind=kind, from_pin="CLK", to_pin="CE")
        for kind in (EntryType.SETUP, EntryType.HOLD)
    ),
    "BUFGCTRL": frozenset(),
}


def _ps(ns: Decimal) -> int:
    ps = ns * PS_PER_NS
    if ps != ps.to_integral_value():
        raise UnmappedTimingError(f"{ns} ns is not a whole number of ps")
    return int(ps)


def _bounds(values: Values, what: str) -> tuple[int, int]:
    if values.min is None or values.max is None or values.typ is not None:
        raise UnmappedTimingError(f"{what}: expected a (min::max) triple, got {values}")
    return _ps(values.min), _ps(values.max)


def _delay_corners(entry: Entry, what: str) -> Corners:
    match entry:
        case Iopath(delay=DelayValues(rvalues=(fast, slow), limits=None)):
            fast_min, fast_max = _bounds(fast, what)
            slow_min, slow_max = _bounds(slow, what)
            return Corners(
                fast_min=fast_min,
                fast_max=fast_max,
                slow_min=slow_min,
                slow_max=slow_max,
            )
        case _:
            raise UnmappedTimingError(
                f"{what}: expected (fast_min::fast_max)(slow_min::slow_max)"
            )


def _check_corners(entry: Entry, what: str) -> Corners:
    match entry:
        case (
            Setup(limit=limit, reference=reference)
            | Hold(limit=limit, reference=reference)
            | Recovery(limit=limit, reference=reference)
            | Removal(limit=limit, reference=reference)
        ):
            if reference.edge != EdgeType.POSEDGE:
                raise UnmappedTimingError(
                    f"{what}: expected a posedge clock, got {reference.edge}"
                )
            low, high = sorted(_bounds(limit, what))
            return Corners(fast_min=low, fast_max=high, slow_min=low, slow_max=high)
        case _:
            raise UnmappedTimingError(
                f"{what}: expected one slow-corner (min::max) triple"
            )


def _entry_key(entry: Entry, what: str) -> SdfEntry:
    match entry:
        case Iopath(input=source, output=sink):
            return SdfEntry(kind=entry.type, from_pin=source.port, to_pin=sink.port)
        case (
            Setup(data=data, reference=reference)
            | Hold(data=data, reference=reference)
            | Recovery(data=data, reference=reference)
            | Removal(data=data, reference=reference)
        ):
            return SdfEntry(kind=entry.type, from_pin=reference.port, to_pin=data.port)
        case _:
            raise UnmappedTimingError(f"{what}: unmapped SDF entry {entry}")


class SdfLibrary:
    def __init__(self, timings_dir: Path) -> None:
        self._timings_dir = timings_dir
        self._files: dict[str, CellsDict] = {}

    def _file(self, sdf_file: str) -> CellsDict:
        if sdf_file not in self._files:
            self._files[sdf_file] = parse_sdf_file(
                self._timings_dir / f"{sdf_file}.sdf"
            ).cells
        return self._files[sdf_file]

    def cell(self, cell: SdfCell) -> dict[SdfEntry, Entry]:
        instances = self._file(cell.sdf_file).get(cell.cell_type)
        if instances is None or cell.instance not in instances:
            raise UnmappedTimingError(f"{cell} is not in {cell.sdf_file}.sdf")
        entries: dict[SdfEntry, Entry] = {}
        for entry in instances[cell.instance]:
            key = _entry_key(entry, str(cell))
            if key in entries:
                raise UnmappedTimingError(f"{cell}: two SDF entries for {key}")
            entries[key] = entry
        return entries

    def cells(self, sdf_file: str) -> tuple[SdfCell, ...]:
        return tuple(
            SdfCell(sdf_file=sdf_file, cell_type=cell_type, instance=instance)
            for cell_type, instances in self._file(sdf_file).items()
            for instance in instances
        )

    def corners(self, cells: Iterable[SdfCell], entry: SdfEntry) -> Corners:
        """The bounds of `entry` over `cells`, which must all have it."""
        values = []
        for cell in cells:
            sdf_entry = self.cell(cell).get(entry)
            if sdf_entry is None:
                raise UnmappedTimingError(f"{cell} has no {entry}")
            what = f"{cell} {entry}"
            values.append(
                _delay_corners(sdf_entry, what)
                if entry.kind == EntryType.IOPATH
                else _check_corners(sdf_entry, what)
            )
        return Corners.envelope(values)


def _resolve(spec: ArcSpec, library: SdfLibrary) -> CellArc:
    def corners(entry: SdfEntry) -> Corners:
        return library.corners(spec.cells, entry)

    match spec.kind:
        case ArcKind.COMBINATIONAL:
            (iopath,) = spec.entries()
            return CombArc(
                from_pin=spec.bel_from, to_pin=spec.bel_to, delay=corners(iopath)
            )
        case ArcKind.CLOCK_TO_Q:
            (iopath,) = spec.entries()
            return ClockToQArc(
                clock=spec.bel_from, output=spec.bel_to, delay=corners(iopath)
            )
        case ArcKind.SETUP_HOLD:
            setup, hold = spec.entries()
            return SetupHoldArc(
                clock=spec.bel_from,
                input=spec.bel_to,
                setup=corners(setup),
                hold=corners(hold),
            )


def _check_sdf_coverage(library: SdfLibrary) -> None:
    consumed: dict[SdfCell, set[SdfEntry]] = {}
    for specs in BEL_ARCS.values():
        for spec in specs:
            for cell in spec.cells:
                consumed.setdefault(cell, set()).update(spec.entries())
    for cell, entries in consumed.items():
        unmapped = set(library.cell(cell)) - entries - DROPPED_ENTRIES[cell.cell_type]
        if unmapped:
            raise UnmappedTimingError(
                f"{cell}: SDF entries without a BEL arc: {sorted(map(str, unmapped))}"
            )


def _check_bel_coverage(bel_pins: Mapping[str, set[str]]) -> None:
    for bel_type, pins in bel_pins.items():
        if bel_type not in BEL_ARCS:
            raise UnmappedTimingError(f"BEL {bel_type} has no SDF arc table")
        timed = {
            pin for spec in BEL_ARCS[bel_type] for pin in (spec.bel_from, spec.bel_to)
        }
        if timed != pins:
            raise UnmappedTimingError(
                f"BEL {bel_type}: pins {sorted(pins)}, SDF arcs cover {sorted(timed)}"
            )


def cell_timing(
    timings_dir: Path, bel_pins: Mapping[str, set[str]]
) -> dict[str, tuple[CellArc, ...]]:
    library = SdfLibrary(timings_dir)
    _check_bel_coverage(bel_pins)
    _check_sdf_coverage(library)
    return {
        bel_type: tuple(_resolve(spec, library) for spec in BEL_ARCS[bel_type])
        for bel_type in bel_pins
    }
