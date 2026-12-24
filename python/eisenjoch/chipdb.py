"""Add FASM names to a nextpnr-himbaechel chip database.

A chip database generator lists the names of its tiles, PIPs and sites in a
:class:`FasmNames` and calls :func:`add_fasm_names` with the finished chip data.
"""

from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass
from enum import Enum, auto
from itertools import combinations

from eisenjoch import eisenjoch as _native


class DeviceDatabaseError(Exception):
    """Raised when a chip database is malformed, or the FASM names do not fit it."""


class Constant(Enum):
    """A net that tie-off sites drive."""

    GND = "gnd"
    VCC = "vcc"


class PipKind(Enum):
    """How a PIP is configured."""

    PROGRAMMABLE = auto()
    """Configuration bits select it."""
    ALWAYS = auto()
    """A permanent connection, without bits."""
    DEFAULT = auto()
    """Connected when nothing else drives the destination, without bits."""
    HINT = auto()
    """A router hint that two outputs carry the same value, without bits."""
    UNDOCUMENTED = auto()
    """The device has the PIP, but the chip database has no feature for it."""


class PinDirection(Enum):
    """Whether a site pin drives its wire."""

    INPUT = auto()
    OUTPUT = auto()


@dataclass(frozen=True, slots=True, kw_only=True)
class Bit:
    """A configuration bit of a feature.

    Two features of a tile that need different values for one bit exclude each other.
    """

    number: int
    """Any number that is unique within the tile type.

    It is not a place in the bitstream.
    """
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
class LutOutput:
    """An output of a LUT."""

    name: str
    inputs: Sequence[str]
    """Pins of the site. Input ``i`` is bit ``i`` of the table index."""
    first_bit: int = 0
    """Entry ``n`` of the table is bit ``first_bit + n`` of :attr:`Lut.init`."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Lut:
    """A LUT of a site."""

    name: str
    init: str
    """The feature whose value holds the tables of all outputs."""
    outputs: Sequence[LutOutput]


@dataclass(frozen=True, slots=True)
class Word:
    """The value of a setting that is a number."""

    feature: str
    """The feature that takes the number."""


@dataclass(frozen=True, slots=True, kw_only=True)
class Setting:
    """A setting of a site, such as ``AFFMUX``."""

    name: str
    value: Word | Mapping[str, Sequence[str]]
    """A number, or the features that each option sets.

    An option without features is a default.
    """


@dataclass(frozen=True, slots=True, kw_only=True)
class Site:
    """A site of a tile type. Each :class:`Tile` gives it a name."""

    site_type: str
    prefix: str | None
    """The start of each feature name of the site, or ``None`` if it is not known."""
    pins: Sequence[Pin]
    luts: Sequence[Lut] = ()
    settings: Sequence[Setting] = ()
    """:func:`site_settings` makes these from the features of the site."""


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


def _bit_values(feature: Feature) -> dict[int, bool]:
    return {bit.number: bit.value for bit in feature.bits}


def _exclude_each_other(features: Iterable[Feature]) -> bool:
    return all(
        any(other.get(number, value) != value for number, value in one.items())
        for one, other in combinations(map(_bit_values, features), 2)
    )


def site_settings(prefix: str, features: Iterable[Feature]) -> list[Setting]:
    """Return settings for the features that start with ``prefix`` and a dot.

    A feature wider than one bit becomes a :class:`Word`. Features ``GROUP.OPTION`` of
    which every two disagree on a bit become the options of ``GROUP``. Any other feature
    becomes a setting with the options ``ON`` and ``OFF``.
    """
    start = f"{prefix}."
    own = {
        feature.name.removeprefix(start): feature
        for feature in features
        if feature.name.startswith(start)
    }
    groups: dict[str, dict[str, Feature]] = {}
    for name, feature in own.items():
        group, dot, option = name.rpartition(".")
        if dot and group not in own and feature.width == 1:
            groups.setdefault(group, {})[option] = feature

    choices = {
        group: options
        for group, options in groups.items()
        if len(options) > 1 and _exclude_each_other(options.values())
    }

    values: dict[str, Word | Mapping[str, Sequence[str]]] = {}
    for name, feature in own.items():
        group = name.rpartition(".")[0]
        if feature.width > 1:
            values[name] = Word(feature.name)
        elif group in choices:
            values[group] = {
                option: (choice.name,) for option, choice in choices[group].items()
            }
        else:
            values[name] = {"ON": (feature.name,), "OFF": ()}
    return [Setting(name=name, value=value) for name, value in values.items()]


def add_fasm_names(chip_data: bytes, *, names: FasmNames) -> bytes:
    """Return ``chip_data`` with ``names`` in its FASM section.

    Names that are already there are replaced. Raises :class:`DeviceDatabaseError` if
    ``chip_data`` is not a chip database or ``names`` does not fit it.
    """
    return _native.add_fasm_names(chip_data, names=names)
