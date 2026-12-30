from dataclasses import dataclass
from pathlib import Path
from typing import TYPE_CHECKING, cast

import pytest
from eisenjoch.chipdb import Contexts

from chip_database.device_section_cli import DeviceSectionError
from chip_database.fabulous_device_section import (
    ChainPlace,
    check_contexts,
    device_section,
    pip_chains,
    register_cell,
)

if TYPE_CHECKING:
    from eisenjoch.eisenjoch import ChipTileType

FIXTURES = Path(__file__).parents[2] / "crates/eisenjoch/tests/fixtures"


@dataclass(frozen=True)
class Pip:
    flags: int


@dataclass(frozen=True)
class Bel:
    name: str
    z: int
    extra: tuple[int, ...]


@dataclass(frozen=True)
class Tile:
    name: str
    pips: list[Pip]
    bels: list[Bel]


def tile_type(*, flags: list[int], contexts: list[int]) -> ChipTileType:
    bels = [
        Bel(name=f"B{z}", z=z, extra=(context,)) for z, context in enumerate(contexts)
    ]
    tile = Tile(name="LUT4AB", pips=[Pip(flag) for flag in flags], bels=bels)
    return cast("ChipTileType", tile)


@pytest.mark.parametrize(
    ("suffix", "ports", "ties", "settings"),
    [
        ("", {"CLK": "CLK", "O": "O"}, {"EN": True, "SR": False}, {}),
        ("E", {"CLK": "CLK", "O": "O", "E": "EN"}, {"SR": False}, {}),
        ("SR", {"CLK": "CLK", "O": "O", "R": "SR"}, {"EN": True}, {}),
        (
            "ESS",
            {"CLK": "CLK", "O": "O", "E": "EN", "S": "SR"},
            {},
            {"SET_NORESET": True},
        ),
    ],
)
def test_the_letters_of_a_register_name_its_pins(
    suffix: str, ports: dict[str, str], ties: dict[str, bool], settings: dict[str, bool]
) -> None:
    cell = register_cell(suffix)
    assert (cell.ports, cell.ties, cell.settings) == (ports, ties, settings)


@pytest.mark.parametrize(
    ("fixture", "logic_cells", "contexts"),
    [
        ("fabulous.bin", ["FABULOUS_LC"], None),
        ("fabulous_cgra.bin", [], Contexts(count=2, crossing_wire_type="NEXT_CYCLE")),
    ],
)
def test_a_fabric_declares_its_logic_cell_and_contexts(
    fixture: str, logic_cells: list[str], contexts: Contexts | None
) -> None:
    section = device_section((FIXTURES / fixture).read_bytes())
    assert [cell.bel_type for cell in section.logic_cells] == logic_cells
    assert section.contexts == contexts
    assert section.sparse_switches


def test_a_database_of_another_architecture_is_refused() -> None:
    chip_data = (FIXTURES / "example.bin").read_bytes()
    with pytest.raises(
        DeviceSectionError, match="Give one of the architecture FABulous"
    ):
        device_section(chip_data)


def test_the_flags_of_a_pip_are_its_place_in_a_chain() -> None:
    chains = pip_chains(tile_type(flags=[0, 1, 3, 0, 1], contexts=[]))
    assert (chains[ChainPlace.START], chains[ChainPlace.END]) == ([1, 4], [2])


def test_an_unknown_place_in_a_chain_is_refused() -> None:
    with pytest.raises(
        DeviceSectionError, match="PIP 1 of tile type LUT4AB has flags 4"
    ):
        pip_chains(tile_type(flags=[0, 4], contexts=[]))


def test_a_context_that_contradicts_the_z_is_refused() -> None:
    check_contexts(tile_type(flags=[], contexts=[0, 0, 1, 1]), contexts=2)
    with pytest.raises(
        DeviceSectionError, match="BEL B1 of tile type LUT4AB is in context 1"
    ):
        check_contexts(tile_type(flags=[], contexts=[0, 1, 0, 1]), contexts=2)
