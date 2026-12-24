"""FASM names that a chip database generator adds."""

from dataclasses import replace
from enum import Enum
from pathlib import Path
from types import MappingProxyType
from typing import cast

import pytest
from conftest import load_example, load_text

from fasm_toolkit import (
    Device,
    DeviceDatabaseError,
    compile_design,
)
from fasm_toolkit.chipdb import (
    Bit,
    FasmNames,
    Feature,
    Lut,
    LutOutput,
    Setting,
    Site,
    TileType,
    Word,
    add_fasm_names,
    site_settings,
)

_TRAILER = 16

_DESIGN = """\
design d for "part-b"
ff = F0 {
  ENABLE
}
lut = L1 {
  INIT[15:0] = 16'h8000
}
q = ff.Q -> LEFT0/OUT -> LEFT1/I0 -> lut.I0
"""

_FASM = """\
{ part = "part-b" }
LEFT0.A.FF.ENABLE
LEFT1.A.INIT[15:0] = 16'h8000
# net q
LEFT0.Q.OUT
LEFT1.IN.I0
"""


@pytest.fixture
def chip_data(source_first_chipdb: Path) -> bytes:
    """Return the chip database without its FASM section."""
    file = source_first_chipdb.read_bytes()
    length = int.from_bytes(file[-_TRAILER : -_TRAILER // 2], "little")
    return file[: -_TRAILER - length]


@pytest.fixture
def names() -> FasmNames:
    """Return the names that the Rust fabric writes into ``source-first.bin``."""
    return load_example("03_add_fasm_names.py").fasm_names()


def _with_tile_type(names: FasmNames, tile_type: TileType) -> FasmNames:
    return replace(names, tile_types={"LOGIC": tile_type})


def test_names_from_python_give_the_same_file_as_from_rust(
    chip_data: bytes, names: FasmNames, source_first_chipdb: Path
) -> None:
    named = add_fasm_names(chip_data, names=names)
    assert named == source_first_chipdb.read_bytes()


def test_design_compiles_with_the_added_names(
    chip_data: bytes, names: FasmNames, tmp_path: Path
) -> None:
    tiles = {
        (x, y): replace(tile, name=f"LEFT{x}", sites=[f"L{x}", f"F{x}"])
        for (x, y), tile in names.tiles.items()
    }
    path = tmp_path / "chipdb.bin"
    path.write_bytes(add_fasm_names(chip_data, names=replace(names, tiles=tiles)))
    device = Device.open(path)
    design = load_text(_DESIGN, folder=tmp_path, device=device)
    compiled = compile_design(design, device=device)
    assert compiled.to_string() == _FASM


def test_any_mapping_and_sequence_is_accepted(
    chip_data: bytes, names: FasmNames
) -> None:
    logic = names.tile_types["LOGIC"]
    same = replace(
        _with_tile_type(
            names,
            replace(
                logic,
                pips=MappingProxyType(dict(logic.pips)),
                features=tuple(logic.features),
            ),
        ),
        parts=tuple(names.parts),
        tiles=MappingProxyType(dict(names.tiles)),
    )
    assert add_fasm_names(chip_data, names=same) == add_fasm_names(
        chip_data, names=names
    )


def test_site_without_luts_and_settings_has_none(
    chip_data: bytes, names: FasmNames, tmp_path: Path
) -> None:
    logic = names.tile_types["LOGIC"]
    sites = [
        Site(site_type=site.site_type, prefix=site.prefix, pins=site.pins)
        for site in logic.sites
    ]
    bare = _with_tile_type(names, replace(logic, sites=sites))
    path = tmp_path / "chipdb.bin"
    path.write_bytes(add_fasm_names(chip_data, names=bare))
    device = Device.open(path)
    site = device.site("X0Y0.A")
    assert (device.luts(site), device.settings(site)) == ((), ())


def test_lut_output_keeps_its_first_bit(
    chip_data: bytes, names: FasmNames, tmp_path: Path
) -> None:
    logic = names.tile_types["LOGIC"]
    site, ff = logic.sites
    outputs = (
        LutOutput(name="LOW", inputs=("I0", "I1", "I2")),
        LutOutput(name="HIGH", inputs=("I2", "I1", "I0"), first_bit=8),
    )
    lut = Lut(name="LUT", init="A.INIT", outputs=outputs)
    split = replace(logic, sites=[replace(site, luts=[lut]), ff])
    path = tmp_path / "chipdb.bin"
    path.write_bytes(add_fasm_names(chip_data, names=_with_tile_type(names, split)))
    device = Device.open(path)
    assert device.lut(site=device.site("X0Y0.A"), name="LUT").outputs == outputs


def test_setting_that_is_no_word_and_no_mapping_is_rejected(
    chip_data: bytes, names: FasmNames
) -> None:
    logic = names.tile_types["LOGIC"]
    lut, ff = logic.sites
    lut = replace(lut, settings=[Setting(name="INIT", value=cast("Word", "A.INIT"))])
    with pytest.raises(TypeError, match="Mapping"):
        add_fasm_names(
            chip_data, names=_with_tile_type(names, replace(logic, sites=[lut, ff]))
        )


def _feature(name: str, *bits: str, width: int = 1) -> Feature:
    return Feature(
        name=name,
        width=width,
        bits=[
            Bit(number=int(bit.removeprefix("!")), value=not bit.startswith("!"))
            for bit in bits
        ],
    )


def _switch(feature: str) -> dict[str, tuple[str, ...]]:
    return {"ON": (feature,), "OFF": ()}


@pytest.mark.parametrize(
    ("prefix", "features", "expected"),
    [
        pytest.param(
            "SLICEL_X0",
            [_feature("SLICEL_X0.ALUT.INIT", width=64)],
            {"ALUT.INIT": Word("SLICEL_X0.ALUT.INIT")},
            id="word",
        ),
        pytest.param(
            "SLICEL_X0",
            [
                _feature("SLICEL_X0.AFFMUX.AX", "!1", "2"),
                _feature("SLICEL_X0.AFFMUX.O5", "1", "!2"),
                _feature("SLICEL_X0.AFFMUX.O6", "!1", "!2"),
            ],
            {
                "AFFMUX": {
                    "AX": ("SLICEL_X0.AFFMUX.AX",),
                    "O5": ("SLICEL_X0.AFFMUX.O5",),
                    "O6": ("SLICEL_X0.AFFMUX.O6",),
                }
            },
            id="options",
        ),
        pytest.param(
            "A",
            [_feature("A.FF.SET", "1"), _feature("A.FF.INIT", "2")],
            {"FF.SET": _switch("A.FF.SET"), "FF.INIT": _switch("A.FF.INIT")},
            id="group without a common bit",
        ),
        pytest.param(
            "A",
            [
                _feature("A.MUX.X", "!1", "2"),
                _feature("A.MUX.Y", "1", "!2"),
                _feature("A.MUX.Z", "3"),
            ],
            {f"MUX.{name}": _switch(f"A.MUX.{name}") for name in "XYZ"},
            id="group with one pair that does not disagree",
        ),
        pytest.param(
            "A",
            [_feature("A.MUX.X", "1"), _feature("A.MUX.Y")],
            {f"MUX.{name}": _switch(f"A.MUX.{name}") for name in "XY"},
            id="group with a feature without bits",
        ),
        pytest.param(
            "A",
            [_feature("A.FF.ZINI", "!1"), _feature("A.ENABLE", "2")],
            {"FF.ZINI": _switch("A.FF.ZINI"), "ENABLE": _switch("A.ENABLE")},
            id="single features",
        ),
        pytest.param(
            "A",
            [
                _feature("A.RAM", "1"),
                _feature("A.RAM.X", "2"),
                _feature("A.RAM.Y", "!2"),
            ],
            {name: _switch(f"A.{name}") for name in ("RAM", "RAM.X", "RAM.Y")},
            id="group with the name of a feature",
        ),
        pytest.param(
            "A",
            [
                _feature("A.X.Y", "1"),
                _feature("A.X.DELAY", "!1", width=5),
                _feature("A.X.Z", "!1"),
            ],
            {
                "X": {"Y": ("A.X.Y",), "Z": ("A.X.Z",)},
                "X.DELAY": Word("A.X.DELAY"),
            },
            id="word beside options",
        ),
        pytest.param(
            "A",
            [_feature("AB.X", "1"), _feature("A", "2"), _feature("B.A.X", "3")],
            {},
            id="other prefixes",
        ),
    ],
)
def test_features_of_a_site_become_settings(
    prefix: str, features: list[Feature], expected: dict[str, object]
) -> None:
    settings = site_settings(prefix, features)
    assert {setting.name: setting.value for setting in settings} == expected
    assert len(settings) == len(expected)


def test_names_that_do_not_fit_are_rejected(chip_data: bytes, names: FasmNames) -> None:
    logic = names.tile_types["LOGIC"]
    pips = {ends: pip for ends, pip in logic.pips.items() if ends != ("I0", "O")}
    incomplete = _with_tile_type(names, replace(logic, pips=pips))
    with pytest.raises(
        DeviceDatabaseError, match="tile type LOGIC has no entry for the PIP from I0"
    ):
        add_fasm_names(chip_data, names=incomplete)


def test_bytes_that_are_no_chip_database_are_rejected(names: FasmNames) -> None:
    with pytest.raises(DeviceDatabaseError, match="magic mismatch"):
        add_fasm_names(b"\x04" + bytes(200), names=names)


def test_kind_of_another_enum_is_rejected(chip_data: bytes, names: FasmNames) -> None:
    other = Enum("PipKind", ["ALWAYS"])
    logic = names.tile_types["LOGIC"]
    pips = {
        ends: pip and replace(pip, kind=other.ALWAYS)
        for ends, pip in logic.pips.items()
    }
    with pytest.raises(TypeError, match="is not a PipKind"):
        add_fasm_names(
            chip_data, names=_with_tile_type(names, replace(logic, pips=pips))
        )
