"""Add the device section to a chip database of nextpnr's `xilinx` architecture.

The architecture says in flags and packed numbers what the section says in lists. This
module reads those numbers, and it checks each one against the wires that it describes.
"""

import argparse
from dataclasses import dataclass, field
from enum import IntEnum
from itertools import groupby
from pathlib import Path
from typing import TYPE_CHECKING

from eisenjoch.chipdb import (
    DeviceSection,
    DeviceSite,
    DeviceTileType,
    LutType,
    SiteVariant,
    add_device_section,
    read_chip_data,
)

if TYPE_CHECKING:
    from collections.abc import Iterable

    from eisenjoch.eisenjoch import ChipPip, ChipTileType

UARCH = "xilinx"
SITE_WIRE_TYPES = ("INTENT_SITE_WIRE", "INTENT_SITE_GND")
GROUND_SLOT = 0
"""The LUT slot that nextpnr keeps for the ground driver of a slice."""

SLICE_LUT = LutType(
    bel_type="SLICE_LUTX",
    inputs=[f"A{index}" for index in range(1, 7)],
    output="O6",
    lower_output="O5",
    write_port=["CLK", "WE", *(f"WA{index}" for index in range(1, 9))],
    write_data=["DI1", "DI2"],
    mode_attributes=["X_LUT_AS_DRAM", "X_LUT_AS_SRL"],
)


class DeviceSectionError(RuntimeError):
    """Raised when the numbers of a chip database contradict its wires."""


class PipClass(IntEnum):
    """The flags of a PIP."""

    TILE_ROUTING = 0
    SITE_ENTRANCE = 1
    SITE_EXIT = 2
    SITE_INTERNAL = 3
    LUT_PERMUTATION = 4
    LUT_ROUTETHRU = 5
    CONST_DRIVER = 6
    UNROUTABLE = 7


@dataclass(frozen=True, slots=True)
class SiteKey:
    """The site of a BEL or PIP in its tile, and the variant of the site that has it."""

    site: int
    variant: int

    @classmethod
    def unpack(cls, packed: int) -> SiteKey | None:
        """Return ``None`` for a BEL or PIP outside every site."""
        return None if packed < 0 else cls(site=packed >> 8, variant=packed & 0xFF)


@dataclass(frozen=True, slots=True)
class PipExtra:
    """The words that the architecture adds to a PIP."""

    site_key: int
    bel_name: int
    config: int

    @property
    def lut_slot(self) -> int:
        return self.config >> 8 & 0xF


@dataclass(slots=True)
class TileFacts:
    """The facts of a tile type, by the numbers that the architecture gives them."""

    chip: ChipTileType
    variants: dict[tuple[int, int], tuple[list[int], list[int]]] = field(
        default_factory=dict
    )
    slots: dict[int, dict[int, int]] = field(default_factory=dict)
    blocked_pips: list[int] = field(default_factory=list)
    site_of: dict[int, int] = field(init=False)
    lut_pins: set[tuple[int, str]] = field(init=False)

    def __post_init__(self) -> None:
        self.site_of = {
            index: wire.flags
            for index, wire in enumerate(self.chip.wires)
            if wire.flags >= 0 and wire.wire_type in SITE_WIRE_TYPES
        }
        self.lut_pins = {
            (pin.wire, pin.name)
            for bel in self.chip.bels
            if bel.bel_type == SLICE_LUT.bel_type
            for pin in bel.pins
        }

    def read(self) -> None:
        for index, bel in enumerate(self.chip.bels):
            key = SiteKey.unpack(bel.site)
            site = None if key is None else key.site
            self.expect(
                f"BEL {bel.name} has a pin outside its site",
                holds=all(self.site_of.get(pin.wire) == site for pin in bel.pins),
            )
            if key is not None and key.variant > 0:
                self.variant(key)[0].append(index)
        pips = [(pip, PipExtra(*pip.extra)) for pip in self.chip.pips]
        for index, (pip, extra) in enumerate(pips):
            self.read_pip(index, pip, extra)
        lut_wires = {wire for slot in self.slots.values() for wire in slot.values()}
        for index, (pip, extra) in enumerate(pips):
            match PipClass(pip.flags):
                case PipClass.LUT_ROUTETHRU:
                    self.read_route_through(index, pip, extra)
                case PipClass.TILE_ROUTING | PipClass.CONST_DRIVER:
                    self.expect(
                        f"PIP {index} starts at the wire of a LUT slot and "
                        "is not a LUT_ROUTETHRU",
                        holds=pip.source not in lut_wires,
                    )
                case PipClass.UNROUTABLE:
                    self.blocked_pips.append(index)

    def read_pip(self, index: int, pip: ChipPip, extra: PipExtra) -> None:
        source, destination = (
            self.site_of.get(wire) for wire in (pip.source, pip.destination)
        )
        pip_class = PipClass(pip.flags)
        match pip_class:
            case PipClass.SITE_ENTRANCE | PipClass.LUT_PERMUTATION:
                agrees = source is None and destination is not None
            case PipClass.SITE_EXIT:
                agrees = source is not None and destination is None
            case PipClass.SITE_INTERNAL:
                agrees = source is not None and source == destination
            case PipClass.UNROUTABLE:
                agrees = True
            case _:
                agrees = source is None and destination is None
        self.expect(f"PIP {index} is not a {pip_class.name} by its wires", holds=agrees)

        if pip_class is PipClass.SITE_INTERNAL:
            key = SiteKey.unpack(extra.site_key)
            if key is None or key.site != source:
                raise self.error(f"PIP {index} names another site than its wires")
            if key.variant > 0:
                self.variant(key)[1].append(index)
        if pip_class is PipClass.LUT_PERMUTATION:
            place, pin = extra.config >> 4 & 0xF, extra.config & 0xF
            self.expect(
                f"PIP {index} does not end at the LUT input that it names",
                holds=(pip.destination, SLICE_LUT.inputs[pin]) in self.lut_pins,
            )
            wire = self.slots.setdefault(extra.lut_slot, {}).setdefault(
                place, pip.source
            )
            self.expect(
                f"PIP {index} starts at another wire of its slot",
                holds=wire == pip.source,
            )

    def read_route_through(self, index: int, pip: ChipPip, extra: PipExtra) -> None:
        to_output_mux, place = bool(extra.config & 1), extra.config >> 1 & 0x7
        self.expect(
            f"PIP {index} starts at another wire than its LUT input",
            holds=self.slots[extra.lut_slot][place] == pip.source,
        )
        if extra.lut_slot == GROUND_SLOT or to_output_mux:
            self.blocked_pips.append(index)

    def variant(self, key: SiteKey) -> tuple[list[int], list[int]]:
        return self.variants.setdefault((key.site, key.variant), ([], []))

    def device_sites(self) -> Iterable[DeviceSite]:
        wires = sorted(self.site_of, key=lambda wire: (self.site_of[wire], wire))
        for site, members in groupby(wires, key=self.site_of.__getitem__):
            last = max((v for s, v in self.variants if s == site), default=0)
            found = [
                self.variants.get((site, variant), ((), ()))
                for variant in range(1, last + 1)
            ]
            yield DeviceSite(
                wires=list(members),
                variants=[SiteVariant(bels=bels, pips=pips) for bels, pips in found],
            )

    def expect(self, message: str, *, holds: bool) -> None:
        if not holds:
            raise self.error(message)

    def error(self, message: str) -> DeviceSectionError:
        return DeviceSectionError(
            f"{message}, in tile type {self.chip.name}. "
            "Generate the chip database again."
        )


def device_section(chip_data: bytes) -> DeviceSection:
    """Return the facts of an `xilinx` chip database, from its flags and packed numbers."""
    chip = read_chip_data(chip_data, pip_words=len(PipExtra.__slots__))
    if chip.uarch != UARCH:
        raise DeviceSectionError(
            f"The chip database is of the architecture {chip.uarch}. "
            f"Give one of the architecture {UARCH}."
        )
    tile_types = []
    for index, tile_type in enumerate(chip.tile_types):
        facts = TileFacts(tile_type)
        facts.read()
        if facts.site_of:
            slots = [facts.slots[slot] for slot in sorted(facts.slots)]
            tile_types.append(
                DeviceTileType(
                    chip_type=index,
                    sites=list(facts.device_sites()),
                    lut_inputs=[
                        [slot[place] for place in sorted(slot)] for slot in slots
                    ],
                    blocked_pips=facts.blocked_pips,
                )
            )
    return DeviceSection(luts=[SLICE_LUT], tile_types=tile_types)


def describe(chip_data: bytes) -> bytes:
    """Return an `xilinx` chip database with its device section."""
    return add_device_section(chip_data, section=device_section(chip_data))


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("chipdb", type=Path, help="Chip database of nextpnr (.bin)")
    parser.add_argument("output", type=Path, help="Chip database with the section")
    args = parser.parse_args()
    args.output.write_bytes(describe(args.chipdb.read_bytes()))


if __name__ == "__main__":
    main()
