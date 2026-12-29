"""Generate an xc7 chipdb with upstream's `xilinx_gen` and real delays inside the sites.

The delays are those of the site pins, the LUTs, the flip-flops, the carry and the slice muxes.
Give the options of `xilinx_gen`: `--xray <prjxray-db/artix7> --device xc7a100t --bba <output.bba>`.
"""

import argparse
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, cast

import parse_sdf
import xilinx_gen
from himbaechel_dbgen.chip import (
    CellTiming,
    Chip,
    ClockEdge,
    PipData,
    TileType,
    TimingPool,
    TimingValue,
)
from xilinx_gen import PipClass

if TYPE_CHECKING:
    from collections.abc import Iterable, Mapping

    from xilinx_device import SitePin, Tile
    from xilinx_gen import PipExtraData

SPEED_GRADE = "DEFAULT"
PS_PER_NS = 1000
SLICE_LETTERS = "ABCD"
ENTRANCES = (PipClass.SITE_ENTRANCE.value, PipClass.LUT_PERMUTATION.value)
LUT_PINS = tuple(f"A{index}" for index in range(1, 7))
CONSTANT_OF_SUFFIX = {"_HARD0": "GND", "_HARD1": "VCC"}


class SiteDelayError(RuntimeError):
    pass


@dataclass(frozen=True)
class SiteDelay:
    """The bounds of a delay in ps in the fast and the slow corner."""

    fast_min: int
    fast_max: int
    slow_min: int
    slow_max: int

    @classmethod
    def of_pin(cls, pin: SitePin) -> SiteDelay:
        low, high = _ps(pin.min_delay()), _ps(pin.max_delay())
        return cls(fast_min=low, fast_max=high, slow_min=low, slow_max=high)

    @classmethod
    def of_corners(cls, *, fast: parse_sdf.Delay, slow: parse_sdf.Delay) -> SiteDelay:
        return cls(
            fast_min=_ps(fast.minv),
            fast_max=_ps(fast.maxv),
            slow_min=_ps(slow.minv),
            slow_max=_ps(slow.maxv),
        )

    def __add__(self, other: SiteDelay) -> SiteDelay:
        return SiteDelay(
            fast_min=self.fast_min + other.fast_min,
            fast_max=self.fast_max + other.fast_max,
            slow_min=self.slow_min + other.slow_min,
            slow_max=self.slow_max + other.slow_max,
        )

    def __sub__(self, other: SiteDelay) -> SiteDelay:
        return SiteDelay(
            fast_min=self.fast_min - other.fast_min,
            fast_max=self.fast_max - other.fast_max,
            slow_min=self.slow_min - other.slow_min,
            slow_max=self.slow_max - other.slow_max,
        )

    @classmethod
    def around(cls, delays: Iterable[SiteDelay]) -> SiteDelay:
        """The closest bounds that hold for each of `delays`."""
        bounds = tuple(delays)
        return cls(
            fast_min=min(delay.fast_min for delay in bounds),
            fast_max=max(delay.fast_max for delay in bounds),
            slow_min=min(delay.slow_min for delay in bounds),
            slow_max=max(delay.slow_max for delay in bounds),
        )

    def class_name(self) -> str:
        return f"SITE_{self.fast_min}_{self.fast_max}_{self.slow_min}_{self.slow_max}"

    def timing_value(self) -> TimingValue:
        return TimingValue(self.fast_min, self.fast_max, self.slow_min, self.slow_max)


NO_DELAY = SiteDelay(fast_min=0, fast_max=0, slow_min=0, slow_max=0)


def _ps(ns: float) -> int:
    return round(ns * PS_PER_NS)


@dataclass(frozen=True)
class MuxInput:
    """An input of a slice mux, such as `O6` of `AOUTMUX`."""

    mux: str
    pin: str


@dataclass(frozen=True)
class RoutingArc:
    """The SDF interconnect that gives the delay of a mux input."""

    instance: str
    source: str
    sink: str


def data_sources(letter: str) -> dict[str, str]:
    """The SDF net on each input that the output and the flip-flop mux of `letter` share."""
    index = SLICE_LETTERS.index(letter)
    low = letter.lower()
    return {
        "O5": f"{low}5lut",
        "O6": f"{low}6lut",
        "CY": f"carry4_co{index}",
        "CARRY4_MUX": f"carry4_co{index}",
        "XOR": f"carry4_o{index}",
        "CARRY4_XOR": f"carry4_o{index}",
        **{"A": {"F7": "f7amux"}, "B": {"F8": "f8mux"}, "C": {"F7": "f7bmux"}, "D": {}}[
            letter
        ],
    }


def mux_arcs(letter: str, *, has_shift_out: bool) -> dict[MuxInput, RoutingArc]:
    low = letter.lower()
    shared = data_sources(letter)
    if has_shift_out and letter == "D":
        shared["MC31"] = "a6lut"
    sources = {
        (f"{letter}OUTMUX", f"{letter}MUX"): {**shared, f"{letter}5Q": f"{low}5ff"},
        (f"{letter}FFMUX", f"{letter}FF"): {**shared, f"{letter}X": f"{low}x"},
        (f"{letter}5FFMUX", f"{letter}5FF"): {"IN_A": f"{low}5lut", "IN_B": f"{low}x"},
        (f"{letter}USED", letter): {"0": f"{low}6lut"},
    }
    return {
        MuxInput(mux, pin): RoutingArc(instance, source, instance.lower())
        for (mux, instance), pins in sources.items()
        for pin, source in pins.items()
    }


CONTROL_ARCS = {
    MuxInput("CEUSEDMUX", "IN"): RoutingArc("AFF", "ce", "aff"),
    MuxInput("SRUSEDMUX", "IN"): RoutingArc("AFF", "sr", "aff"),
}


@dataclass(frozen=True)
class PinArc:
    source: str
    sink: str


type Arcs = Mapping[PinArc, SiteDelay]


@dataclass(frozen=True)
class RegisterCheck:
    """The bounds of the setup and the hold time of a register input in ps."""

    setup_min: int
    setup_max: int
    hold_min: int
    hold_max: int

    @classmethod
    def around(cls, checks: Iterable[RegisterCheck]) -> RegisterCheck:
        bounds = tuple(checks)
        return cls(
            setup_min=min(check.setup_min for check in bounds),
            setup_max=max(check.setup_max for check in bounds),
            hold_min=min(check.hold_min for check in bounds),
            hold_max=max(check.hold_max for check in bounds),
        )


type SdfCells = Mapping[tuple[str, str], parse_sdf.CellData]

FLIP_FLOPS = ("REG_INIT_FF", "FF_INIT")
CHECK_OF_PIN = {
    "D": (("SETUP", "HOLD"), "DIN", ("",)),
    "CE": (("SETUP", "HOLD"), "CE", ("",)),
    "SR": (("RECOVERY", "REMOVAL"), "SR", ("_QH", "_QL")),
}


def arcs_of(cells: SdfCells, *cell_types: str) -> dict[PinArc, SiteDelay]:
    """The delay bounds of each IOPATH of the cells of `cell_types`."""
    found: dict[PinArc, list[SiteDelay]] = {}
    for (cell_type, _), cell in cells.items():
        if cell_type not in cell_types:
            continue
        for entry in cell.entries:
            if isinstance(entry, parse_sdf.IOPath):
                delay = SiteDelay.of_corners(fast=entry.rising, slow=entry.falling)
                arc = PinArc(entry.from_pin, entry.to_pin)
                found.setdefault(arc, []).append(delay)
    return {arc: SiteDelay.around(delays) for arc, delays in found.items()}


def timing_checks(sdf: Path) -> dict[tuple[str, str, str], tuple[int, int]]:
    """The bounds of each timing check in ps, by cell type, check and pin.

    Upstream's `parse_sdf` drops the RECOVERY and REMOVAL checks.
    """
    checks = {}
    for cell in parse_sdf.parse_sexpr_file(str(sdf))[1:]:
        if cell[0] != "CELL":
            continue
        for section in cell[3:]:
            if section[0] != "TIMINGCHECK":
                continue
            for check, pin, _, bounds in (
                entry for entry in section[1:] if len(entry) == 4
            ):
                delay = parse_sdf.parse_delay(bounds[0])
                checks[cell[1][1], check, pin] = (_ps(delay.minv), _ps(delay.maxv))
    return checks


def register_checks(sdf: Path) -> dict[str, RegisterCheck]:
    """The checks of each `SLICE_FFX` input that hold for both flip-flops of a letter."""
    checks = timing_checks(sdf)
    found = {}
    for pin, ((setup, hold), sdf_pin, suffixes) in CHECK_OF_PIN.items():
        cell_types = [f"{flop}{suffix}" for flop in FLIP_FLOPS for suffix in suffixes]
        found[pin] = RegisterCheck.around(
            RegisterCheck(*checks[cell, setup, sdf_pin], *checks[cell, hold, sdf_pin])
            for cell in cell_types
        )
    return found


@dataclass(frozen=True)
class SliceDelays:
    lut: SiteDelay
    muxes: Mapping[MuxInput, SiteDelay]
    lut5: Arcs
    carry: Arcs
    clock_to_q: SiteDelay
    checks: Mapping[str, RegisterCheck]

    @classmethod
    def load(cls, sdf: Path) -> SliceDelays:
        cells = parse_sdf.parse_sdf_file(str(sdf)).cells
        routing = {
            inst.partition("/")[2]: cell.interconnect
            for (cell_type, inst), cell in cells.items()
            if cell_type == "ROUTING_BEL"
        }
        has_shift_out = ("a6lut", "dmux") in routing["DMUX"]
        sources = dict(CONTROL_ARCS)
        for letter in SLICE_LETTERS:
            sources |= mux_arcs(letter, has_shift_out=has_shift_out)
        muxes = {}
        for mux_input, arc in sources.items():
            delay = routing[arc.instance][arc.source, arc.sink]
            muxes[mux_input] = SiteDelay.of_corners(
                fast=delay.rising, slow=delay.falling
            )
        carry = arcs_of(cells, "CARRY4", "CARRY4_O5")
        for letter in SLICE_LETTERS:
            from_x = arcs_of(cells, f"CARRY4_{letter}X")
            extra = SiteDelay.around(
                delay - carry[arc] for arc, delay in from_x.items()
            )
            muxes[MuxInput(f"{letter}CY0", f"{letter}X")] = extra
            muxes[MuxInput(f"{letter}CY0", "O5")] = NO_DELAY
        lut_types = {cell_type for cell_type, _ in cells if cell_type.startswith("LUT")}
        lut_arcs = arcs_of(cells, *lut_types)
        lut6 = {lut_arcs[PinArc(pin, "O6")] for pin in LUT_PINS}
        if len(lut6) != 1:
            raise SiteDelayError(
                f"{sdf} gives {len(lut6)} delays for a LUT6. One is needed."
            )
        return cls(
            lut=lut6.pop(),
            muxes=muxes,
            lut5={
                arc: delay
                for arc, delay in lut_arcs.items()
                if arc.sink == "O5" and arc.source in LUT_PINS
            },
            carry=carry,
            clock_to_q=arcs_of(cells, *FLIP_FLOPS)[PinArc("CLK", "Q")],
            checks=register_checks(sdf),
        )


def set_cell_timings(timing: TimingPool, slices: Mapping[str, SliceDelays]) -> None:
    """Replace the stub delays of the LUT, flip-flop and carry cells of a slice.

    A cell type has one set of delays, so each is a bound for both slice types.
    """
    by_type = tuple(slices.values())
    strs = timing.strs
    cell_types = timing.get_speed_grade(SPEED_GRADE).cell_types
    index_of = {cell.type_variant.index: index for index, cell in enumerate(cell_types)}

    def around(arcs: Iterable[Arcs]) -> dict[PinArc, SiteDelay]:
        each = tuple(arcs)
        return {
            arc: SiteDelay.around(delays[arc] for delays in each) for arc in each[0]
        }

    lut = cell_types[index_of[strs.id("SLICE_LUTX").index]]
    for output in ("O5", "O6"):
        lut.pin_data[output].comb_arcs.clear()
    lut6 = SiteDelay.around(delays.lut for delays in by_type)
    lut_arcs = around(delays.lut5 for delays in by_type)
    lut_arcs |= {PinArc(pin, "O6"): lut6 for pin in LUT_PINS}
    for arc, delay in lut_arcs.items():
        lut.add_comb_arc(arc.source, arc.sink, delay.timing_value())

    carry = CellTiming(strs, "CARRY4")
    for arc, delay in around(delays.carry for delays in by_type).items():
        carry.add_comb_arc(arc.source, arc.sink, delay.timing_value())

    flop = CellTiming(strs, "SLICE_FFX")
    clock_to_q = SiteDelay.around(delays.clock_to_q for delays in by_type)
    flop.add_clock_out("CK", "Q", ClockEdge.RISING, clock_to_q.timing_value())
    for pin in CHECK_OF_PIN:
        check = RegisterCheck.around(delays.checks[pin] for delays in by_type)
        flop.add_setup_hold(
            "CK",
            pin,
            ClockEdge.RISING,
            setup=TimingValue(check.setup_min, check.setup_max),
            hold=TimingValue(check.hold_min, check.hold_max),
        )
    for cell in (carry, flop):
        cell_types[index_of[cell.type_variant.index]] = cell


def pip_class(ch: Chip, delay: SiteDelay) -> int:
    """The index of the pip class of `delay`, which the first call registers."""
    name = delay.class_name()
    known = name in ch.timing.pip_classes
    index = ch.timing.pip_class_idx(name)
    if not known:
        ch.timing.set_pip_class(SPEED_GRADE, name, delay=delay.timing_value())
    return index


def set_site_delays(
    *, ch: Chip, tt: TileType, tile: Tile, slices: Mapping[str, SliceDelays]
) -> None:
    """Give the pips into a site, through a LUT or through a slice mux their delay."""
    slice_of = {
        site.index: slices[site.site_type()]
        for site in tile.sites()
        if site.site_type() in slices
    }
    pins = {
        ch.strs.id(pin.tile_wire().name()).index: pin
        for site in tile.sites()
        for variant in site.available_variants()
        for pin in site.variant(variant).pins()
        if pin.tile_wire() is not None
    }
    muxes = {
        site: {
            (ch.strs.id(source.mux).index, ch.strs.id(source.pin).index): delay
            for source, delay in delays.muxes.items()
        }
        for site, delays in slice_of.items()
    }

    def delay_of(pip: PipData) -> SiteDelay | None:
        extra = cast("PipExtraData", pip.extra_data)
        site = extra.site_key >> 8
        if pip.flags in ENTRANCES:
            return SiteDelay.of_pin(pins[tt.wires[pip.src_wire].name.index])
        if pip.flags == PipClass.LUT_ROUTETHRU.value:
            pin = pins[tt.wires[pip.src_wire].name.index]
            return SiteDelay.of_pin(pin) + slice_of[site].lut
        if pip.flags == PipClass.SITE_INTERNAL.value and site in muxes:
            return muxes[site].get((extra.bel_name.index, extra.pip_config))
        return None

    for pip in tt.pips:
        delay = delay_of(pip)
        if delay is not None:
            pip.timing_idx = pip_class(ch, delay)


def set_site_constants(*, ch: Chip, tt: TileType) -> None:
    """Mark the hard-wired site wires, such as `CYINITGND_HARD0`, as sources of their constant."""
    constants = {
        index: ch.strs.id(constant)
        for name, index in tuple(ch.strs.strs.items())
        for suffix, constant in CONSTANT_OF_SUFFIX.items()
        if name.endswith(suffix)
    }
    for wire in tt.wires:
        if wire.name.index in constants:
            wire.const_value = constants[wire.name.index]


def main() -> None:
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--xray", type=Path, required=True)
    xray = parser.parse_known_args()[0].xray
    slices = {
        site_type: SliceDelays.load(xray / "timings" / f"{site_type.lower()}.sdf")
        for site_type in ("SLICEL", "SLICEM")
    }
    import_tiletype = xilinx_gen.import_tiletype

    def import_timed_tiletype(ch: Chip, tile: Tile) -> None:
        import_tiletype(ch, tile)
        set_site_delays(ch=ch, tt=ch.tile_types[-1], tile=tile, slices=slices)
        set_site_constants(ch=ch, tt=ch.tile_types[-1])

    import_bram_timings = xilinx_gen.import_bram_timings

    def import_cell_timings(timing: TimingPool, sdf: parse_sdf.SDFData) -> None:
        import_bram_timings(timing, sdf)
        set_cell_timings(timing, slices)

    xilinx_gen.import_bram_timings = import_cell_timings  # ty: ignore[invalid-assignment]
    xilinx_gen.import_tiletype = import_timed_tiletype  # ty: ignore[invalid-assignment]
    xilinx_gen.main()


if __name__ == "__main__":
    main()
