"""The BELs that stand for the sites of an xc7 tile."""

import re
from typing import TYPE_CHECKING

from eisenjoch.chipdb import DeviceSection, LutType, read_chip_data
from himbaechel_dbgen.chip import PinType, TileType

if TYPE_CHECKING:
    from collections.abc import Callable

    from chip_database.prjxray import XraySite

LUT_INPUTS = 6
SLICE_Z_SLOTS = 12
SLICE_LETTERS = "ABCD"

SLICE_SITES = frozenset({"SLICEL", "SLICEM"})
BUFG_SITES = frozenset({"BUFGCTRL"})
NOTIONAL_BUFFERS = frozenset({"BUFHCE", "BUFIO", "BUFR", "BUFMRCE"})
"""Buffers whose delay is a guess, because the generators have no SDF cell for them."""

_CLOCK_MANAGER_OUTPUTS = "(CLKFBOUT|CLKOUT|DO|DRDY|LOCKED|PSDONE).*"
_SERDES_OUTPUTS = "(CNTVALUEOUT|DATAOUT|DDLY|OFB|OQ|SHIFTOUT).*"
_BRAM_OUTPUTS = "(CASCADEOUT|DBITERR|DO|ECCPARITY|RDADDRECC|SBITERR).*"
_NO_OUTPUTS = "(?!)"

RESOURCE_SITES = {
    **dict.fromkeys(NOTIONAL_BUFFERS, "O"),
    **dict.fromkeys(("MMCME2_ADV", "PLLE2_ADV"), _CLOCK_MANAGER_OUTPUTS),
    "IDELAYCTRL": "RDY",
    **dict.fromkeys(("IDELAYE2", "ILOGICE3", "OLOGICE3"), _SERDES_OUTPUTS),
    "DSP48E1": "(ACOUT|BCOUT|CARRYCASCOUT|CARRYOUT|MULTSIGNOUT|OVERFLOW|P|UNDERFLOW|XOROUT).*",
    **dict.fromkeys(
        ("RAMB18E1", "FIFO18E1", "RAMB36E1", "FIFO36E1", "RAMBFIFO36E1"), _BRAM_OUTPUTS
    ),
    **dict.fromkeys(
        (
            "BSCAN",
            "CAPTURE",
            "DCIRESET",
            "FRAME_ECC",
            "ICAP",
            "STARTUP",
            "USR_ACCESS",
            "XADC",
        ),
        _NO_OUTPUTS,
    ),
}
"""Each site type that becomes a BEL, with a guess at its output pins.

prjxray gives the wire of a pin but not its direction.
"""

BEL_ALIASES = {
    "RAMBFIFO36E1": ("RAMBFIFO36E1", "RAMB36E1", "FIFO36E1"),
    "RAMB18E1": ("RAMB18E1", "FIFO18E1"),
    "FIFO18E1": ("RAMB18E1", "FIFO18E1"),
}
"""The primitive names that netlists use for a BRAM site."""

VECTOR_PINS = frozenset(
    [
        "A",
        "ACIN",
        "ACOUT",
        "ADDRARDADDR",
        "ADDRATIEHIGH",
        "ADDRBTIEHIGH",
        "ADDRBWRADDR",
        "ALUMODE",
        "B",
        "BCIN",
        "BCOUT",
        "C",
        "CARRYOUT",
        "CASCADEINA",
        "CASCADEINB",
        "CASCADEOUTA",
        "CASCADEOUTB",
        "DADDR",
        "DI",
        "DIADI",
        "DIBDI",
        "DIPADIP",
        "DIPBDIP",
        "DO",
        "DOADO",
        "DOBDO",
        "DOPADOP",
        "DOPBDOP",
        "INMODE",
        "OPMODE",
        "P",
        "PATTERN",
        "PCIN",
        "PCOUT",
        "RDADDR",
        "RDCOUNT",
        "TESTIN",
        "WEA",
        "WEBWE",
        "WRADDR",
        "WRCOUNT",
    ]
)


def bel_types_of(site_type: str) -> tuple[str, ...]:
    return BEL_ALIASES.get(site_type, (site_type,))


def pin_direction(site_type: str, pin: str) -> PinType:
    is_output = re.fullmatch(RESOURCE_SITES[site_type], pin.upper())
    return PinType.OUTPUT if is_output else PinType.INPUT


def logical_pin_names(pin: str) -> list[str]:
    """Return the raw name and the bracketed names that Yosys gives a vector pin."""
    match = re.fullmatch(r"([A-Z_]+?)([LU]?)([0-9]+)", pin.upper())
    if match is None or match[1] not in VECTOR_PINS:
        return [pin]
    base, half, index = match.groups()
    halves = [f"{base}{half}[{index}]"] if half else []
    return [pin, f"{base}[{index}]", *halves]


def site_wires(site: XraySite, rename: Callable[[str], str] = str) -> dict[str, str]:
    """Return the tile wire of each connected pin."""
    return {
        name: rename(pin["wire"])
        for name, pin in site["site_pins"].items()
        if pin is not None
    }


def add_slice_bels(
    tt: TileType, wires: dict[str, str], *, z: int, ffs: int = 1, latch: bool = True
) -> None:
    """Add LUT6, DFF and DLATCH BELs on the site pin wires of one SLICEL or SLICEM."""
    a1 = wires["A1"]
    prefix = a1[: a1.rfind("A1")]
    clock = wires["CLK"]
    for letter in SLICE_LETTERS:
        output, data, state = wires[letter], wires[f"{letter}X"], wires[f"{letter}Q"]
        lut = tt.create_bel(f"{prefix}{letter}_LUT", "LUT6", z=z)
        for j in range(LUT_INPUTS):
            tt.add_bel_pin(lut, f"I[{j}]", wires[f"{letter}{j + 1}"], PinType.INPUT)
        tt.add_bel_pin(lut, "F", output, PinType.OUTPUT)
        z += 1

        registers = [
            (f"FF{copy}" if ffs > 1 else "FF", "DFF", "CLK") for copy in range(ffs)
        ]
        if latch:
            registers.append(("LATCH", "DLATCH", "G"))
        for name, bel_type, clock_pin in registers:
            register = tt.create_bel(f"{prefix}{letter}_{name}", bel_type, z=z)
            tt.add_bel_pin(register, "D", data, PinType.INPUT)
            tt.add_bel_pin(register, clock_pin, clock, PinType.INPUT)
            tt.add_bel_pin(register, "Q", state, PinType.OUTPUT)
            z += 1

        tt.create_pip(output, data)

    lut_inputs = range(1, LUT_INPUTS + 1)
    for letter in SLICE_LETTERS:
        for pin in (*lut_inputs, "X"):
            tt.create_pip("GND", wires[f"{letter}{pin}"])
            tt.create_pip("VCC", wires[f"{letter}{pin}"])
    tt.create_pip("GND", clock)
    tt.create_pip("VCC", clock)


def site_pin_section(chip_data: bytes) -> DeviceSection:
    """Return the facts of a device whose BELs are on the site pin wires, without sites."""
    inputs = [f"I[{j}]" for j in range(LUT_INPUTS)]
    tile_types = read_chip_data(chip_data).tile_types
    has_buffers = any(
        bel.bel_type == "BUFG" for tile in tile_types for bel in tile.bels
    )
    return DeviceSection(
        luts=[LutType(bel_type="LUT6", inputs=inputs, output="F")],
        clock_buffers=["BUFG"] if has_buffers else [],
    )


def add_site_bel(
    tt: TileType,
    site: XraySite,
    wires: dict[str, str],
    *,
    z: int,
    bel_type: str,
    suffix: str,
) -> None:
    """Add one BEL for a site. The 18K and 36K BELs of a BRAM do not exclude each other."""
    bel = tt.create_bel(f"{site['name']}_{suffix}", bel_type, z=z)
    seen = set()
    for pin, wire in sorted(wires.items()):
        direction = pin_direction(site["type"], pin)
        for name in logical_pin_names(pin):
            if name not in seen:
                seen.add(name)
                tt.add_bel_pin(bel, name, wire, direction)


def add_bufg_bel(
    tt: TileType, site: XraySite, wires: dict[str, str], *, z: int
) -> None:
    """Add a BUFGCTRL site as the BUFG primitive that Yosys emits."""
    bel = tt.create_bel(site["name"], "BUFG", z=z)
    tt.add_bel_pin(bel, "I", wires["I"] if "I" in wires else wires["I0"], PinType.INPUT)
    tt.add_bel_pin(bel, "O", wires["O"], PinType.OUTPUT)
