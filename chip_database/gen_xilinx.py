"""Generate an xc7 chipdb with upstream's `xilinx_gen` and real delays inside the sites.

The delays are those of the site pins, the LUTs and the slice output muxes. Give the options of
`xilinx_gen`: `--xray <prjxray-db/artix7> --device xc7a100t --bba <output.bba>`.
"""

import argparse
from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, cast

import parse_sdf
import xilinx_gen
from himbaechel_dbgen.chip import Chip, PipData, TileType, TimingValue
from xilinx_gen import PipClass

if TYPE_CHECKING:
    from collections.abc import Mapping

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

    def class_name(self) -> str:
        return f"SITE_{self.fast_min}_{self.fast_max}_{self.slow_min}_{self.slow_max}"

    def timing_value(self) -> TimingValue:
        return TimingValue(self.fast_min, self.fast_max, self.slow_min, self.slow_max)


def _ps(ns: float) -> int:
    return round(ns * PS_PER_NS)


@dataclass(frozen=True)
class MuxInput:
    """An input of a slice output mux, such as `O6` of `AOUTMUX`."""

    mux: str
    pin: str


def mux_sources(letter: str) -> dict[str, str]:
    """The SDF net that drives each input of the output mux of `letter`."""
    index = SLICE_LETTERS.index(letter)
    low = letter.lower()
    return {
        "O5": f"{low}5lut",
        "O6": f"{low}6lut",
        f"{letter}5Q": f"{low}5ff",
        "CY": f"carry4_co{index}",
        "CARRY4_MUX": f"carry4_co{index}",
        "XOR": f"carry4_o{index}",
        "CARRY4_XOR": f"carry4_o{index}",
        **{"A": {"F7": "f7amux"}, "B": {"F8": "f8mux"}, "C": {"F7": "f7bmux"}, "D": {}}[
            letter
        ],
    }


@dataclass(frozen=True)
class SliceDelays:
    lut: SiteDelay
    muxes: Mapping[MuxInput, SiteDelay]

    @classmethod
    def load(cls, sdf: Path) -> SliceDelays:
        cells = parse_sdf.parse_sdf_file(str(sdf)).cells
        routing = {
            inst.partition("/")[2]: cell.interconnect
            for (cell_type, inst), cell in cells.items()
            if cell_type == "ROUTING_BEL"
        }
        muxes = {}
        for letter in SLICE_LETTERS:
            sources = mux_sources(letter)
            if letter == "D" and ("a6lut", "dmux") in routing["DMUX"]:
                sources["MC31"] = "a6lut"
            for pin, source in sources.items():
                arc = routing[f"{letter}MUX"][source, f"{letter.lower()}mux"]
                muxes[MuxInput(f"{letter}OUTMUX", pin)] = SiteDelay.of_corners(
                    fast=arc.rising, slow=arc.falling
                )
        iopaths = {
            SiteDelay.of_corners(fast=entry.rising, slow=entry.falling)
            for cell in cells.values()
            for entry in cell.entries
            if isinstance(entry, parse_sdf.IOPath)
            and entry.to_pin == "O6"
            and entry.from_pin in LUT_PINS
        }
        if len(iopaths) != 1:
            raise SiteDelayError(
                f"{sdf} gives {len(iopaths)} delays for a LUT6. One is needed."
            )
        return cls(lut=iopaths.pop(), muxes=muxes)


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
    """Give the pips into a site, through a LUT or through a slice output mux their delay."""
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

    xilinx_gen.import_tiletype = import_timed_tiletype  # ty: ignore[invalid-assignment]
    xilinx_gen.main()


if __name__ == "__main__":
    main()
