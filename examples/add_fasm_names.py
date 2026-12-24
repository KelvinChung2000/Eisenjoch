"""Add FASM names to chip data, as a chip database generator does.

Run with ``uv run python examples/03_add_fasm_names.py``. The chip data has two tiles of
the type ``LOGIC``, each with a LUT and a flip-flop. It comes from a file that has names
already, and the new names replace them.
"""

from pathlib import Path
from tempfile import TemporaryDirectory

from fasm_toolkit import Device, PinDirection, PipKind
from fasm_toolkit.chipdb import (
    Bit,
    FasmNames,
    Feature,
    Lut,
    LutOutput,
    Pin,
    Pip,
    Setting,
    Site,
    Tile,
    TileType,
    Word,
    add_fasm_names,
    site_settings,
)

CHIP_DATA = Path(__file__).parent.parent / "tests" / "data" / "source-first.bin"

SWITCHES = [("IN", "I0"), ("IN", "I3"), ("OUT", "I1"), ("Q", "OUT")]


def _enable(name: str, *, bit: int) -> Feature:
    return Feature(name=name, bits=[Bit(number=bit)])


def _pins(names: str, direction: PinDirection) -> list[Pin]:
    return [Pin(name=name, wire=name, direction=direction) for name in names.split()]


FEATURES = [
    _enable("IN.I0", bit=0),
    _enable("IN.I3", bit=1),
    _enable("OUT.I1", bit=2),
    _enable("Q.OUT", bit=3),
    _enable("O.OUT", bit=4),
    _enable("SPINE.CLK", bit=8),
    _enable("OUT.DRIVE", bit=5),
    Feature(
        name="A.INIT",
        width=16,
        bits=[Bit(address=0, number=16), Bit(address=15, number=31)],
    ),
    _enable("A.FF.ENABLE", bit=6),
    _enable("A.FF.BYPASS", bit=7),
]


def logic_tile_type() -> TileType:
    """Name each PIP, site and feature of ``LOGIC``."""
    switches: dict[tuple[str, str], Pip | None] = {
        (source, destination): Pip(
            kind=PipKind.PROGRAMMABLE, feature=f"{source}.{destination}"
        )
        for source, destination in SWITCHES
    }
    return TileType(
        chip_type="LOGIC",
        pips=switches
        | {
            ("I0", "O"): None,
            ("O", "D"): Pip(kind=PipKind.ALWAYS, feature=None),
            ("O", "OUT"): Pip(
                kind=PipKind.PROGRAMMABLE,
                feature="O.OUT",
                needs=["A.FF.BYPASS", "OUT.DRIVE"],
            ),
            ("SPINE", "CLK"): Pip(
                kind=PipKind.PROGRAMMABLE, feature="SPINE.CLK", needs_other_tiles=True
            ),
        },
        sites=[
            Site(
                site_type="LUT4",
                prefix="A",
                pins=_pins("I0 I1 I2 I3", PinDirection.INPUT)
                + _pins("O", PinDirection.OUTPUT),
                luts=[
                    Lut(
                        name="LUT",
                        init="A.INIT",
                        outputs=[LutOutput(name="O", inputs=["I0", "I1", "I2", "I3"])],
                    )
                ],
                settings=[Setting(name="INIT", value=Word("A.INIT"))],
            ),
            Site(
                site_type="FF",
                prefix="A.FF",
                pins=_pins("D", PinDirection.INPUT) + _pins("Q", PinDirection.OUTPUT),
                settings=site_settings("A.FF", FEATURES),
            ),
        ],
        features=FEATURES,
    )


def fasm_names() -> FasmNames:
    """Name the whole grid, which is two tiles wide and one tile high."""
    return FasmNames(
        known_ids=["LOGIC", "OUT"],
        parts=["part-a", "part-b"],
        tile_types={"LOGIC": logic_tile_type()},
        tiles={
            (x, 0): Tile(
                name=f"X{x}Y0", tile_type="LOGIC", sites=[f"X{x}Y0.A", f"X{x}Y0.A.FF"]
            )
            for x in range(2)
        },
    )


def main() -> str:
    """Return the features that connect the LUT to the output of a tile."""
    named = add_fasm_names(CHIP_DATA.read_bytes(), names=fasm_names())
    with TemporaryDirectory(ignore_cleanup_errors=True) as directory:
        chipdb = Path(directory) / "chipdb.bin"
        chipdb.write_bytes(named)
        device = Device.open(chipdb)
        tile = device.tile("X0Y0")
        pip = device.pip(
            source=device.wire(tile=tile, name="O"),
            destination=device.wire(tile=tile, name="OUT"),
        )
        return "".join(f"{feature.name}\n" for feature in device.configuration(pip))


if __name__ == "__main__":
    print(main(), end="")
