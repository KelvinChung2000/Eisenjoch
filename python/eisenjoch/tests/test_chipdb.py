"""FASM names that a chip database generator adds."""

import importlib.util
from dataclasses import replace
from enum import Enum
from pathlib import Path
from types import MappingProxyType, ModuleType
from typing import cast

import pytest

from eisenjoch.chipdb import (
    Bit,
    DeviceDatabaseError,
    DeviceSection,
    DeviceSite,
    DeviceTileType,
    FasmNames,
    Feature,
    LutType,
    Setting,
    SiteVariant,
    TileType,
    Word,
    add_device_section,
    add_fasm_names,
    read_chip_data,
    site_settings,
)

_ROOT = Path(__file__).parents[3]
_SOURCE_FIRST = _ROOT / "crates/himbaechel-fixtures/data/source-first.bin"
_TRAILER = 16


def _without_last_section(file: bytes) -> bytes:
    length = int.from_bytes(file[-_TRAILER : -_TRAILER // 2], "little")
    return file[: -_TRAILER - length]


@pytest.fixture
def example() -> ModuleType:
    path = _ROOT / "examples/add_fasm_names.py"
    spec = importlib.util.spec_from_file_location(path.stem, path)
    assert spec is not None
    assert spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@pytest.fixture
def chip_data() -> bytes:
    """Return the chip database without its FASM section."""
    return _without_last_section(_SOURCE_FIRST.read_bytes())


@pytest.fixture
def names(example: ModuleType) -> FasmNames:
    """Return the names that the Rust fabric writes into ``source-first.bin``."""
    return example.fasm_names()


def _with_tile_type(names: FasmNames, tile_type: TileType) -> FasmNames:
    return replace(names, tile_types={"LOGIC": tile_type})


def test_names_from_python_give_the_same_file_as_from_rust(
    chip_data: bytes, names: FasmNames
) -> None:
    named = add_fasm_names(chip_data, names=names)
    assert named == _SOURCE_FIRST.read_bytes()


def _device_section(*, site_wires: list[int]) -> DeviceSection:
    lut = LutType(bel_type="LUT", inputs=["A", "B"], output="F", lower_output="G")
    site = DeviceSite(wires=site_wires, variants=[SiteVariant(pips=[4])])
    logic = DeviceTileType(
        chip_type=0, sites=[site], lut_inputs=[(1, 2)], blocked_pips=[7]
    )
    return DeviceSection(luts=[lut], tile_types=[logic])


def test_the_device_section_and_the_names_survive_each_other(
    chip_data: bytes, names: FasmNames
) -> None:
    section = _device_section(site_wires=[5, 6])
    names_last = add_fasm_names(
        add_device_section(add_fasm_names(chip_data, names=names), section=section),
        names=names,
    )
    assert names_last == add_device_section(_SOURCE_FIRST.read_bytes(), section=section)
    without_names = _without_last_section(names_last)
    assert add_fasm_names(without_names, names=names) == _SOURCE_FIRST.read_bytes()


def test_a_device_section_that_contradicts_the_chip_data_is_refused() -> None:
    section = _device_section(site_wires=[5])
    with pytest.raises(DeviceDatabaseError, match=r"variant of site 0 .* PIP 4"):
        add_device_section(_SOURCE_FIRST.read_bytes(), section=section)


def test_the_chip_data_of_a_tile_type_can_be_read() -> None:
    logic = read_chip_data(_SOURCE_FIRST.read_bytes()).tile_types[0]
    pip = logic.pips[4]
    assert logic.name == "LOGIC"
    assert logic.wires[pip.source].name == "O"
    assert logic.wires[pip.destination].name == "D"
    assert (pip.flags, pip.extra) == (0, [])


def test_example_gives_a_chip_database_with_fasm_names(example: ModuleType) -> None:
    context = example.main()
    assert (context.width, context.height) == (2, 1)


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
            {"X": {"Y": ("A.X.Y",), "Z": ("A.X.Z",)}, "X.DELAY": Word("A.X.DELAY")},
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
