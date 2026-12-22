"""Adds FASM names to a nextpnr-himbaechel chip database.

A chip database generator lists the names of its tiles, PIPs and sites in a
:class:`FasmNames` and calls :func:`add_fasm_names` with the finished chip data.
"""

from collections.abc import Mapping, Sequence
from dataclasses import dataclass

from fasm_toolkit import _native
from fasm_toolkit.device import Constant, PinDirection, PipKind


@dataclass(frozen=True, slots=True, kw_only=True)
class Bit:
    """A configuration bit of a feature."""

    number: int
    """Any number that is unique within the tile type."""
    address: int = 0
    """The place in the value of the feature."""
    value: bool = True


@dataclass(frozen=True, slots=True, kw_only=True)
class Feature:
    """A feature of a tile type, such as ``A.FF.ENABLE``."""

    name: str
    """The name without the tile."""
    bits: Sequence[Bit]
    """Empty for a feature that sets nothing."""
    width: int = 1


@dataclass(frozen=True, slots=True, kw_only=True)
class Pin:
    """A pin of a site."""

    name: str
    wire: str
    """A wire of the chip tile type."""
    direction: PinDirection
    constant: Constant | None = None
    """The constant that the pin drives."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Site:
    """A site of a tile type. Each :class:`Tile` gives it a name."""

    site_type: str
    prefix: str | None
    """The start of each feature name of the site, or ``None`` if it is not known."""
    pins: Sequence[Pin]


@dataclass(frozen=True, slots=True, kw_only=True)
class Pip:
    """How FASM configures a PIP."""

    kind: PipKind
    feature: str | None
    """The feature that names the PIP. It names no other PIP."""
    needs: Sequence[str] = ()
    """The other features that switch the PIP on."""
    through: int | None = None
    """The index in ``sites`` of the site that the PIP passes through."""
    needs_other_tiles: bool = False
    """Whether the PIP also needs features in other tiles."""


@dataclass(frozen=True, slots=True, kw_only=True)
class TileType:
    """The names of a tile type. Tiles of one chip tile type can have different ones."""

    chip_type: str
    """A tile type of the chip data."""
    pips: Mapping[tuple[str, str], Pip | None]
    """Every PIP of the chip tile type, by source and destination wire.

    ``None`` is a PIP inside a site, which has no FASM name.
    """
    sites: Sequence[Site]
    features: Sequence[Feature]
    """All features of the tile type, those of its PIPs included."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Tile:
    """The names of a tile and its sites."""

    name: str
    tile_type: str
    """A key of :attr:`FasmNames.tile_types`."""
    sites: Sequence[str]
    """One for each site of the tile type, in its order."""


@dataclass(frozen=True, slots=True, kw_only=True)
class FasmNames:
    """The FASM names of a chip database."""

    known_ids: Sequence[str]
    """The strings of the generator's ``constids.inc``, in file order.

    Empty for a generator without that file.
    """
    parts: Sequence[str]
    """The parts that the chip database serves. There is at least one."""
    tile_types: Mapping[str, TileType]
    tiles: Mapping[tuple[int, int], Tile]
    """Every tile of the grid, by X and Y."""


def add_fasm_names(chip_data: bytes, *, names: FasmNames) -> bytes:
    """Return ``chip_data`` with ``names``, for :meth:`Device.open` to read.

    Names that are already there are replaced. Raises
    :class:`~fasm_toolkit.DeviceDatabaseError` if ``chip_data`` is not a chip database
    or ``names`` does not fit it.
    """
    return _native.add_fasm_names(chip_data, names=names)
