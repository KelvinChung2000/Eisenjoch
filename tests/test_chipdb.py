"""FASM names that a chip database generator adds."""

from dataclasses import replace
from enum import Enum
from pathlib import Path
from types import MappingProxyType

import pytest
from conftest import load_example

from fasm_toolkit import (
    Device,
    DeviceDatabaseError,
    compile_design,
    parse_design,
)
from fasm_toolkit.chipdb import FasmNames, TileType, add_fasm_names

_TRAILER = 16

_DESIGN = """\
inst "ff" FF at F0 {
  ENABLE
}
inst "lut" LUT4 at L1 {
  INIT[15:0] = 16'h8000
}
net "q" {
  outpin "ff" Q
  inpin "lut" I0
  pip LEFT0 Q -> OUT
  pip LEFT1 IN -> I0
}
"""

_FASM = """\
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
    compiled = compile_design(parse_design(_DESIGN), device=Device.open(path))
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
