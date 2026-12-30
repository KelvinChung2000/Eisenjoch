from dataclasses import dataclass, field, replace
from typing import TYPE_CHECKING, cast

import pytest
from eisenjoch.chipdb import DeviceSite, SiteVariant

from chip_database.xilinx_device_section import (
    SLICE_LUT,
    DeviceSectionError,
    PipClass,
    TileFacts,
)

if TYPE_CHECKING:
    from eisenjoch.eisenjoch import ChipTileType

ONE_VARIANT = 1 << 8 | 1
"""Variant 1 of site 1."""
SLOT = 3 << 8


@dataclass(frozen=True)
class Pin:
    name: str
    wire: int


@dataclass(frozen=True)
class Bel:
    name: str
    bel_type: str
    site: int
    pins: list[Pin]


@dataclass(frozen=True)
class Wire:
    flags: int
    wire_type: str = "INTENT_SITE_WIRE"


@dataclass(frozen=True)
class Pip:
    source: int
    destination: int
    flags: PipClass
    extra: tuple[int, int, int] = (-1, 0, 0)


@dataclass(frozen=True)
class Tile:
    """Wires 0 to 2 are outside, 3 to 5 are in site 1, and 6 is a constant."""

    name: str = "CLB"
    wires: list[Wire] = field(
        default_factory=lambda: [
            *[Wire(-1, "GENERIC")] * 3,
            *[Wire(1)] * 3,
            Wire(0, "GND"),
        ]
    )
    bels: list[Bel] = field(
        default_factory=lambda: [
            Bel("LUT", SLICE_LUT.bel_type, 1 << 8, [Pin("A1", 3), Pin("A2", 4)]),
            Bel("PAD", "PAD", ONE_VARIANT, [Pin("O", 5)]),
            Bel("GND", "PSEUDO_GND", -1, [Pin("Y", 6)]),
        ]
    )
    pips: list[Pip] = field(
        default_factory=lambda: [
            Pip(0, 3, PipClass.LUT_PERMUTATION, (1 << 8, 0, SLOT)),
            Pip(1, 3, PipClass.LUT_PERMUTATION, (1 << 8, 0, SLOT | 1 << 4)),
            Pip(1, 4, PipClass.LUT_PERMUTATION, (1 << 8, 0, SLOT | 1 << 4 | 1)),
            Pip(1, 2, PipClass.LUT_ROUTETHRU, (1 << 8, 0, SLOT | 1 << 1)),
            Pip(1, 0, PipClass.LUT_ROUTETHRU, (1 << 8, 0, SLOT | 1 << 1 | 1)),
            Pip(3, 5, PipClass.SITE_INTERNAL, (ONE_VARIANT, 0, 0)),
            Pip(5, 2, PipClass.SITE_EXIT),
            Pip(2, 0, PipClass.TILE_ROUTING),
            Pip(2, 1, PipClass.UNROUTABLE),
        ]
    )


def read(tile: Tile) -> TileFacts:
    facts = TileFacts(cast("ChipTileType", tile))
    facts.read()
    return facts


def test_the_numbers_of_the_architecture_become_lists() -> None:
    facts = read(Tile())
    assert facts.slots == {3: {0: 0, 1: 1}}
    assert facts.blocked_pips == [4, 8]
    assert list(facts.device_sites()) == [
        DeviceSite(wires=[3, 4, 5], variants=[SiteVariant(bels=[1], pips=[5])])
    ]


@pytest.mark.parametrize(
    ("pip", "changed", "condition"),
    [
        (6, {"destination": 3}, "PIP 6 is not a SITE_EXIT by its wires"),
        (7, {"flags": PipClass.SITE_ENTRANCE}, "PIP 7 is not a SITE_ENTRANCE"),
        (5, {"extra": (2 << 8, 0, 0)}, "PIP 5 names another site"),
        (0, {"extra": (1 << 8, 0, SLOT | 1)}, "PIP 0 does not end at the LUT input"),
        (2, {"source": 0}, "PIP 2 starts at another wire of its slot"),
        (3, {"source": 0}, "PIP 3 starts at another wire than its LUT input"),
        (7, {"source": 0}, "PIP 7 starts at the wire of a LUT slot"),
    ],
)
def test_a_number_that_contradicts_the_wires_is_refused(
    pip: int, changed: dict[str, object], condition: str
) -> None:
    pips = Tile().pips
    pips[pip] = replace(pips[pip], **changed)
    with pytest.raises(DeviceSectionError, match=condition):
        read(Tile(pips=pips))


def test_a_bel_with_a_pin_outside_its_site_is_refused() -> None:
    bels = [Bel("PAD", "PAD", 1 << 8, [Pin("O", 2)])]
    with pytest.raises(DeviceSectionError, match="BEL PAD has a pin outside its site"):
        read(Tile(bels=bels, pips=[]))
