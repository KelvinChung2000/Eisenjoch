"""Add FASM names and device facts to a nextpnr-himbaechel chip database.

A chip database generator lists the names of its tiles, PIPs and sites in a
:class:`FasmNames` and calls :func:`add_fasm_names` with the finished chip data.
It lists the facts of its LUTs and sites in a :class:`DeviceSection` and calls
:func:`add_device_section`. Each function keeps what the other one added.
"""

from dataclasses import dataclass
from enum import Enum, auto
from typing import TYPE_CHECKING

from eisenjoch import eisenjoch as _native

if TYPE_CHECKING:
    from collections.abc import Iterable, Mapping, Sequence

    from eisenjoch.eisenjoch import ChipData


class DeviceDatabaseError(Exception):
    """Raised when a chip database is malformed, or a section does not fit it."""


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


def site_settings(prefix: str, features: Iterable[Feature]) -> list[Setting]:
    """Return settings for the features that start with ``prefix`` and a dot.

    A feature wider than one bit becomes a :class:`Word`. Features ``GROUP.OPTION`` of
    which every two disagree on a bit become the options of ``GROUP``. Any other feature
    becomes a setting with the options ``ON`` and ``OFF``.
    """
    return [
        Setting(
            name=name,
            value=Word(value)
            if isinstance(value, str)
            else {option: tuple(sets) for option, sets in value},
        )
        for name, value in _native.site_settings(prefix, features)
    ]


def add_fasm_names(chip_data: bytes, *, names: FasmNames) -> bytes:
    """Return ``chip_data`` with ``names`` in its FASM section.

    Names that are already there are replaced. Raises :class:`DeviceDatabaseError` if
    ``chip_data`` is not a chip database or ``names`` does not fit it.
    """
    return _native.add_fasm_names(chip_data, names=names)


def add_fasm_names_file(chip_data: bytes, *, file: str) -> bytes:
    """Return ``chip_data`` with the names of ``file``, the JSON text of a names file.

    Raises :class:`DeviceDatabaseError` if ``file`` is malformed or belongs to another chip
    database.
    """
    return _native.add_fasm_names_file(chip_data, file=file)


@dataclass(frozen=True, slots=True, kw_only=True)
class LutType:
    """The BELs of one type that hold a LUT.

    Two of them that share input wires are a fractured LUT.
    """

    bel_type: str
    inputs: Sequence[str]
    """The table inputs. Input ``i`` is bit ``i`` of the address in the table."""
    output: str
    lower_output: str | None = None
    """The output of the half that has fewer inputs."""
    table: str = "INIT"
    """The parameter of a cell that holds its table."""
    write_port: Sequence[str] = ()
    """The pins that only a memory uses: its write address, clock and write enable."""
    write_data: Sequence[str] = ()
    mode_attributes: Sequence[str] = ()
    """A cell with one of these attributes is a memory or a shift register."""


@dataclass(frozen=True, slots=True, kw_only=True)
class SiteVariant:
    """The BELs and PIPs that a site has in one variant only."""

    bels: Sequence[int] = ()
    pips: Sequence[int] = ()


@dataclass(frozen=True, slots=True, kw_only=True)
class DeviceSite:
    """The wires of a site. A BEL is in the site that has the wires of its pins."""

    wires: Sequence[int]
    variants: Sequence[SiteVariant] = ()
    """The first one is variant 1. A site that uses none of them is in variant 0."""


@dataclass(frozen=True, slots=True, kw_only=True)
class DeviceTileType:
    """The sites and LUT slots of a tile type.

    A number of a wire, BEL or PIP is its place in the tile type of the chip data.
    """

    chip_type: int
    """The place of the tile type in the chip data."""
    sites: Sequence[DeviceSite] = ()
    lut_inputs: Sequence[Sequence[int]] = ()
    """The wires outside the site that feed each LUT slot, in the order of its inputs."""
    blocked_pips: Sequence[int] = ()
    """The PIPs that no net may use."""


@dataclass(frozen=True, slots=True, kw_only=True)
class DeviceSection:
    """The facts of a device that the wires, BELs and PIPs do not show."""

    luts: Sequence[LutType] = ()
    tile_types: Sequence[DeviceTileType] = ()
    """Only the tile types that have a site or a LUT slot."""


def add_device_section(chip_data: bytes, *, section: DeviceSection) -> bytes:
    """Return ``chip_data`` with ``section`` as its device section.

    A section that is already there is replaced. Raises :class:`DeviceDatabaseError` if
    ``chip_data`` is not a chip database or ``section`` does not fit it.
    """
    return _native.add_device_section(chip_data, section=section)


def read_chip_data(chip_data: bytes, *, pip_words: int = 0) -> ChipData:
    """Return the tile types of a chip database, for a tool that makes a section.

    ``pip_words`` is the number of words that each PIP with extra data has there. Raises
    :class:`DeviceDatabaseError` if ``chip_data`` is not a chip database.
    """
    return _native.read_chip_data(chip_data, pip_words=pip_words)
