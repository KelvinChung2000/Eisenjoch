"""Cell timing of the BELs of upstream's xilinx chip database from the prjxray SDF files.

A cell takes the timing variants that its attribute TIMING_VARIANTS names, else that of its type.
"""

from __future__ import annotations

import re
from collections import defaultdict
from dataclasses import dataclass
from typing import TYPE_CHECKING

from himbaechel_dbgen.chip import ClockEdge, TimingValue
from sdf_toolkit.core import EntryType

from chip_database.xc7_cell_timing import (
    LUT_INPUTS,
    SLICE_LETTERS,
    Corners,
    SdfCell,
    SdfEntry,
    SdfLibrary,
    UnmappedTimingError,
    bufg_cells,
    ff_cells,
    lut_cells,
    slice_cells,
)

if TYPE_CHECKING:
    from collections.abc import Collection, Iterator, Mapping
    from pathlib import Path

    from himbaechel_dbgen.chip import CellTiming, Chip

SPEED_GRADE = "DEFAULT"
SDF_CLOCKS = frozenset({"CLK", "CLKARDCLKL", "CLKARDCLKU", "CLKBWRCLKL", "CLKBWRCLKU"})
SLICES = ("slicel", "slicem")
LUT_PINS = tuple(f"A{index}" for index in range(1, LUT_INPUTS + 1))
SET_RESET_CELLS = (
    "FF_INIT_QH",
    "FF_INIT_QL",
    "REG_INIT_FF_QH",
    "REG_INIT_FF_QL",
)
HOLD_KIND_OF_SETUP_KIND = {
    EntryType.SETUP: EntryType.HOLD,
    EntryType.RECOVERY: EntryType.REMOVAL,
}
DSP_FILES = ("DSP_L", "DSP_R")
BLOCK_RAM_FILES = ("BRAM_L", "BRAM_R")
WRITE_MODES = {"WRITE_FIRST": "WF", "READ_FIRST": "RF", "NO_CHANGE": "NC"}

Pins = dict[str, tuple[str, ...]]


@dataclass(frozen=True)
class SdfImport:
    """The entries that `cells` have in common, and the BEL pins or buses of each SDF pin.

    An entry with a pin in `dropped` is left out. Any other pin without BEL pins is an error.
    """

    cells: tuple[SdfCell, ...]
    pins: Mapping[str, tuple[str, ...]]
    dropped: frozenset[str] = frozenset()


@dataclass(frozen=True)
class TimingVariant:
    name: str
    bel_type: str
    imports: tuple[SdfImport, ...]
    edge: ClockEdge


@dataclass(frozen=True)
class BelArc:
    """An SDF entry between two BEL pins."""

    kind: EntryType
    from_pin: str
    to_pin: str
    clocked: bool


def _same(*pins: str) -> Pins:
    return {pin: (pin,) for pin in pins}


def _letters(cell_types: Mapping[str, str], suffix: str) -> tuple[SdfCell, ...]:
    return tuple(
        cell
        for letter in SLICE_LETTERS
        for cell in slice_cells(cell_types, f"{{site}}/{letter}{suffix}")
    )


def _both_slices(cell_type: str, *instances: str) -> tuple[SdfCell, ...]:
    return tuple(
        cell
        for instance in instances
        for cell in slice_cells(dict.fromkeys(SLICES, cell_type), instance)
    )


def _slicem(cell_type: str) -> tuple[SdfCell, ...]:
    return slice_cells({"slicem": cell_type}, "{site}")


LUT_READ_6 = SdfImport(
    cells=lut_cells(), pins=_same(*LUT_PINS, "O6"), dropped=frozenset({"CLK"})
)
LUT_READ_5 = SdfImport(
    cells=_letters({"slicel": "LUT5", "slicem": "LUT_OR_MEM5LRAM"}, "5LUT"),
    pins=_same(*LUT_PINS[:5], "O5"),
    dropped=frozenset({"CLK"}),
)
LUT_WRITE_ADDRESS = SdfImport(
    cells=_slicem("LUT_OR_MEM6LRAM"),
    pins=_same("CLK", *(f"WA{index}" for index in range(1, 9)), "WE"),
)
LUT_WRITE_DATA = SdfImport(
    cells=_letters({"slicem": "LUT_OR_MEM6LRAM"}, "6LUT"),
    pins=_same("CLK", "DI1"),
    dropped=frozenset({"O6", "DI2"}),
)


def _lut_memory_variants(edge: ClockEdge, suffix: str) -> tuple[TimingVariant, ...]:
    ram_6 = SdfImport(
        cells=_letters({"slicem": "LUT_OR_MEM6LRAM"}, "6LUT"),
        pins=_same(*LUT_PINS, "CLK", "O6", "DI1", "DI2"),
    )
    ram_5 = (
        SdfImport(
            cells=_slicem("LUT_OR_MEM5LRAM"),
            pins=_same("CLK", *(f"WA{index}" for index in range(1, 6)), "WE"),
        ),
        SdfImport(
            cells=_letters({"slicem": "LUT_OR_MEM5LRAM"}, "5LUT"),
            pins=_same(*LUT_PINS[:5], "CLK", "O5", "DI1"),
        ),
    )
    shift_register = (
        SdfImport(cells=_slicem("LUT_OR_MEM6SHFREG"), pins=_same("CLK", "WE")),
        SdfImport(
            cells=_letters({"slicem": "LUT_OR_MEM6SHFREG"}, "6LUT"),
            pins=_same("CLK", "O6", "MC31", "DI1", "DI2"),
        ),
        LUT_READ_6,
    )
    return tuple(
        TimingVariant(
            name=name + suffix, bel_type="SLICE_LUTX", imports=imports, edge=edge
        )
        for name, imports in (
            ("LUT_OR_MEM6LRAM", (LUT_WRITE_ADDRESS, ram_6)),
            ("LUT_OR_MEM5LRAM", ram_5),
            ("LUT_OR_MEM6SHFREG", shift_register),
        )
    )


def _flip_flop(edge: ClockEdge, suffix: str) -> TimingVariant:
    """The SDF files check SR for an asynchronous flip-flop only. A synchronous one takes that too."""
    return TimingVariant(
        name=f"SLICE_FFX{suffix}",
        bel_type="SLICE_FFX",
        imports=(
            SdfImport(
                cells=ff_cells(),
                pins={"CLK": ("CK",), "DIN": ("D",), "Q": ("Q",), "CE": ("CE",)},
            ),
            *(
                SdfImport(
                    cells=_both_slices(cell_type, "{site}"),
                    pins={"CLK": ("CK",), "SR": ("SR",)},
                    dropped=frozenset({"Q"}),
                )
                for cell_type in SET_RESET_CELLS
            ),
        ),
        edge=edge,
    )


def _mux(name: str, *instances: str) -> TimingVariant:
    cells = _both_slices("SELMUX2_1", *(f"{{site}}/{mux}" for mux in instances))
    pins = _same("0", "1", "S0", "OUT")
    return TimingVariant(
        name=name,
        bel_type="SELMUX2_1",
        edge=ClockEdge.RISING,
        imports=(SdfImport(cells=cells, pins=pins),),
    )


def _carry() -> TimingVariant:
    outputs = tuple(f"{kind}{index}" for kind in ("CO", "O") for index in range(4))
    data = tuple(f"DI{index}" for index in range(4))
    select = tuple(f"S{index}" for index in range(4))
    cell_types = ("CARRY4_O5", *(f"CARRY4_{letter}X" for letter in SLICE_LETTERS))
    return TimingVariant(
        name="CARRY4",
        bel_type="CARRY4",
        edge=ClockEdge.RISING,
        imports=(
            SdfImport(
                cells=_both_slices("CARRY4", "{site}"),
                pins=_same("CIN", "CYINIT", *select, *outputs),
            ),
            *(
                SdfImport(
                    cells=_both_slices(cell_type, "{site}"),
                    pins=_same(*data, *outputs),
                )
                for cell_type in cell_types
            ),
        ),
    )


SLICE_VARIANTS = (
    TimingVariant(
        name="SLICE_LUTX",
        bel_type="SLICE_LUTX",
        edge=ClockEdge.RISING,
        imports=(LUT_READ_6, LUT_READ_5, LUT_WRITE_ADDRESS, LUT_WRITE_DATA),
    ),
    *_lut_memory_variants(ClockEdge.RISING, ""),
    *_lut_memory_variants(ClockEdge.FALLING, "_NEGEDGE"),
    _flip_flop(ClockEdge.RISING, ""),
    _flip_flop(ClockEdge.FALLING, "_NEGEDGE"),
    _mux("SELMUX2_1", "F7AMUX", "F7BMUX", "F8MUX"),
    _mux("F7MUX", "F7AMUX", "F7BMUX"),
    _mux("F8MUX", "F8MUX"),
    _carry(),
)

CLOCK_BUFFER = TimingVariant(
    name="BUFGCTRL",
    bel_type="BUFGCTRL",
    edge=ClockEdge.RISING,
    imports=(SdfImport(cells=bufg_cells(), pins={"I": ("I0", "I1"), "O": ("O",)}),),
)

BLOCK_RAM_PINS: dict[str, Pins] = {
    "RAMB18E1": {
        "CLKARDCLKL": ("CLKARDCLK",),
        "CLKARDCLKU": ("CLKARDCLK",),
        "CLKBWRCLKU": ("CLKBWRCLK",),
        "ADDRAU": ("ADDRARDADDR",),
        "ADDRBU": ("ADDRBWRADDR",),
        "WEAU": ("WEA",),
        "WEBU": ("WEBWE",),
        "ENARDENU": ("ENARDEN",),
        "ENBWRENU": ("ENBWREN",),
        "RSTRAMAU": ("RSTRAMARSTRAM",),
        "RSTRAMBU": ("RSTRAMB",),
        "REGCEAL": ("REGCEAREGCE",),
        "REGCEBU": ("REGCEB",),
        "RSTREGAU": ("RSTREGARSTREG",),
        "RSTREGBU": ("RSTREGB",),
    },
    "RAMB36E1": {
        **_same("CLKARDCLKL", "CLKARDCLKU", "CLKBWRCLKU"),
        "ADDRAU": (*(f"ADDRARDADDRL{bit}" for bit in range(15)), "ADDRARDADDRU"),
        "ADDRA15L": ("ADDRARDADDRL15",),
        "ADDRBU": (*(f"ADDRBWRADDRL{bit}" for bit in range(15)), "ADDRBWRADDRU"),
        "ADDRB15L": ("ADDRBWRADDRL15",),
        "WEAU": ("WEAL", "WEAU"),
        "WEBU": ("WEBWEL", "WEBWEU"),
        "ENARDENU": ("ENARDENL", "ENARDENU"),
        "ENBWRENU": ("ENBWRENL", "ENBWRENU"),
        "RSTRAMAU": ("RSTRAMARSTRAML", "RSTRAMARSTRAMU"),
        "RSTRAMBU": ("RSTRAMBL", "RSTRAMBU"),
        "REGCEAL": ("REGCEAREGCEL", "REGCEAREGCEU"),
        "REGCEBU": ("REGCEBL", "REGCEBU"),
        "RSTREGAU": ("RSTREGARSTREGL", "RSTREGARSTREGU"),
        "RSTREGBU": ("RSTREGBL", "RSTREGBU"),
    },
}
BLOCK_RAM_DATA: Pins = {
    "DIADIU": ("DIADI",),
    "DIPADIPU": ("DIPADIP",),
    "DIBDIU": ("DIBDI",),
    "DIPBDIPU": ("DIPBDIP",),
    "DOADOU": ("DOADO",),
    "DOPADOPU": ("DOPADOP",),
    "DOBDOU": ("DOBDO",),
    "DOPBDOPU": ("DOPBDOP",),
}
PORT_INPUTS = {
    "A": frozenset({"DIADIU", "DIPADIPU"}),
    "B": frozenset({"DIBDIU", "DIPBDIPU"}),
}


def _block_ram_cells(cell_type: str) -> tuple[SdfCell, ...]:
    return tuple(
        SdfCell(sdf_file=sdf_file, cell_type=cell_type, instance="RAMBFIFO36E1")
        for sdf_file in BLOCK_RAM_FILES
    )


def _block_ram_variants(memory: str) -> Iterator[TimingVariant]:
    pins = BLOCK_RAM_PINS[memory] | BLOCK_RAM_DATA

    def variant(name: str, *imports: tuple[str, frozenset[str]]) -> TimingVariant:
        return TimingVariant(
            name=f"{memory}_{name}",
            bel_type=f"{memory}_{memory}",
            edge=ClockEdge.RISING,
            imports=tuple(
                SdfImport(cells=_block_ram_cells(cell_type), pins=pins, dropped=dropped)
                for cell_type, dropped in imports
            ),
        )

    everything: frozenset[str] = frozenset()
    top_bits = {"RAMB18E1": frozenset({"ADDRA15L", "ADDRB15L"}), "RAMB36E1": everything}
    yield variant(
        "CONTROL",
        ("RAMBFIFO36E1", top_bits[memory]),
        ("RAMBFIFO36E1_ISFIFO_FALSE", everything),
    )
    for mode, short in WRITE_MODES.items():

        def written(ports: str, short: str = short) -> str:
            return (
                f"RAMBFIFO36E1RAM_MODE_RAMB18{ports}_U_WRITE_MODE_U_{short}"
                "_EN_ECC_READ_FALSE_EN_ECC_WRITE_FALSE"
            )

        yield variant(f"WRITE_A_{mode}", (written("TDP"), PORT_INPUTS["B"]))
        yield variant(f"WRITE_B_{mode}", (written("TDP"), PORT_INPUTS["A"]))
        yield variant(f"WRITE_SDP_{mode}", (written("SDP"), everything))
    for name, ports, port in (
        ("READ_A", "TDP", "A"),
        ("READ_B", "TDP", "B"),
        ("READ_SDP_B", "SDP", "B"),
    ):
        read = f"RAMBFIFO36E1RAM_MODE_U_RAMB18{ports}_U_DO{port}_REG_U"
        yield variant(
            f"{name}_DO{port}_REG_0", (f"{read}_0_EN_ECC_READ_FALSE", everything)
        )
        yield variant(
            f"{name}_DO{port}_REG_1",
            (f"{read}_1_EN_ECC_READ_FALSE", everything),
            (f"RAMBFIFO36E1_DO{port}_REG_U_1", everything),
        )


DSP_PINS = _same(
    *("A", "ACIN", "ACOUT", "ALUMODE", "B", "BCIN", "BCOUT", "C", "CARRYCASCIN"),
    *("CARRYCASCOUT", "CARRYIN", "CARRYINSEL", "CARRYOUT", "CEA1", "CEA2", "CEAD"),
    *("CEALUMODE", "CEB1", "CEB2", "CEC", "CECARRYIN", "CECTRL", "CED", "CEINMODE"),
    *("CEM", "CEP", "CLK", "D", "INMODE", "MULTSIGNIN", "MULTSIGNOUT", "OPMODE"),
    *("OVERFLOW", "P", "PATTERNBDETECT", "PATTERNDETECT", "PCIN", "PCOUT", "RSTA"),
    *("RSTALLCARRYIN", "RSTALUMODE", "RSTB", "RSTC", "RSTCTRL", "RSTD", "RSTINMODE"),
    *("RSTM", "RSTP", "UNDERFLOW"),
)


def _dsp_variants(library: SdfLibrary) -> Iterator[TimingVariant]:
    """One variant for each cell type of the SDF, which names the registers that it is for."""
    left, right = DSP_FILES
    for cell in library.cells(left):
        twin = SdfCell(sdf_file=right, cell_type=cell.cell_type, instance=cell.instance)
        yield TimingVariant(
            name=cell.cell_type,
            bel_type="DSP48E1_DSP48E1",
            edge=ClockEdge.RISING,
            imports=(SdfImport(cells=(cell, twin), pins=DSP_PINS),),
        )


def variants(library: SdfLibrary) -> tuple[TimingVariant, ...]:
    return (
        *SLICE_VARIANTS,
        CLOCK_BUFFER,
        *_block_ram_variants("RAMB18E1"),
        *_block_ram_variants("RAMB36E1"),
        *_dsp_variants(library),
    )


def _bel_pins(name: str, pins: Collection[str]) -> tuple[str, ...]:
    """The pin `name`, or the pins of the bus `name`."""
    if name in pins:
        return (name,)
    bits = tuple(pin for pin in pins if re.fullmatch(rf"{name}\d+", pin))
    if not bits:
        raise UnmappedTimingError(f"No BEL has the pin or the bus {name}")
    return bits


def _entries(source: SdfImport, library: SdfLibrary) -> frozenset[SdfEntry]:
    kept = {
        frozenset(
            entry
            for entry in library.cell(cell)
            if not {entry.from_pin, entry.to_pin} & source.dropped
        )
        for cell in source.cells
    }
    if len(kept) != 1:
        raise UnmappedTimingError(f"{source.cells} do not have the same SDF entries")
    return kept.pop()


def variant_arcs(
    variant: TimingVariant, library: SdfLibrary, pins: Collection[str]
) -> dict[BelArc, Corners]:
    """The arcs of `variant` on a BEL with `pins`. An arc of several imports has the bounds of all."""
    found: defaultdict[BelArc, list[Corners]] = defaultdict(list)
    for source in variant.imports:
        buses = {
            name: tuple(bit for bus in bel_pins for bit in _bel_pins(bus, pins))
            for name, bel_pins in source.pins.items()
        }
        for entry in _entries(source, library):
            unmapped = {entry.from_pin, entry.to_pin} - buses.keys()
            if unmapped:
                raise UnmappedTimingError(
                    f"{variant.name}: the SDF pins {sorted(unmapped)} have no BEL pin"
                )
            corners = library.corners(source.cells, entry)
            for from_pin in buses[entry.from_pin]:
                for to_pin in buses[entry.to_pin]:
                    arc = BelArc(
                        kind=entry.kind,
                        from_pin=from_pin,
                        to_pin=to_pin,
                        clocked=entry.from_pin in SDF_CLOCKS,
                    )
                    found[arc].append(corners)
    return {arc: Corners.envelope(values) for arc, values in found.items()}


def _timing_value(corners: Corners) -> TimingValue:
    return TimingValue(
        corners.fast_min, corners.fast_max, corners.slow_min, corners.slow_max
    )


def _write(
    cell: CellTiming, variant: TimingVariant, arcs: Mapping[BelArc, Corners]
) -> None:
    for arc, corners in arcs.items():
        match arc.kind:
            case EntryType.IOPATH if arc.clocked:
                cell.add_clock_out(
                    arc.from_pin, arc.to_pin, variant.edge, _timing_value(corners)
                )
            case EntryType.IOPATH:
                cell.add_comb_arc(arc.from_pin, arc.to_pin, _timing_value(corners))
            case EntryType.SETUP | EntryType.RECOVERY:
                hold = BelArc(
                    kind=HOLD_KIND_OF_SETUP_KIND[arc.kind],
                    from_pin=arc.from_pin,
                    to_pin=arc.to_pin,
                    clocked=arc.clocked,
                )
                cell.add_setup_hold(
                    arc.from_pin,
                    arc.to_pin,
                    variant.edge,
                    _timing_value(corners),
                    _timing_value(arcs[hold]),
                )
            case EntryType.HOLD | EntryType.REMOVAL:
                pass
            case kind:
                raise UnmappedTimingError(f"{variant.name}: unmapped SDF entry {kind}")


def pins_by_bel_type(ch: Chip) -> dict[str, frozenset[str]]:
    names = {index: name for name, index in ch.strs.strs.items()}
    pins: defaultdict[str, set[str]] = defaultdict(set)
    for tile_type in ch.tile_types:
        for bel in tile_type.bels:
            pins[names[bel.bel_type.index]].update(
                names[pin.name.index] for pin in bel.pins
            )
    return {bel_type: frozenset(names) for bel_type, names in pins.items()}


def add_cell_timing(ch: Chip, timings_dir: Path) -> None:
    """Give `ch` the timing variants of its BEL types, in the place of upstream's of that name."""
    library = SdfLibrary(timings_dir)
    pins = pins_by_bel_type(ch)
    chosen = variants(library)
    names = {ch.strs.id(variant.name) for variant in chosen}
    grade = ch.timing.get_speed_grade(SPEED_GRADE)
    grade.cell_types = [
        cell for cell in grade.cell_types if cell.type_variant not in names
    ]
    for variant in chosen:
        arcs = variant_arcs(variant, library, pins[variant.bel_type])
        _write(ch.timing.add_cell_variant(SPEED_GRADE, variant.name), variant, arcs)
