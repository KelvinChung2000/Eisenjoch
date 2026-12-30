"""Add the device section to a chip database of FABulous's `himbaechel_db` exporter.

The exporter gives the context of a BEL and the place of a PIP in a chain as numbers, and
nothing of the logic cell. This module reads the numbers and it knows the logic cell.
"""

from enum import IntEnum
from typing import TYPE_CHECKING

from eisenjoch.chipdb import (
    ConfiguredCell,
    Contexts,
    DeviceSection,
    DeviceTileType,
    LogicCell,
    OptionalPin,
    RegisterCell,
    TableCell,
    read_chip_data,
)

from chip_database.device_section_cli import DeviceSectionError, run

if TYPE_CHECKING:
    from eisenjoch.eisenjoch import ChipTileType

UARCH = "FABulous"
NEXT_CONTEXT_WIRES = "NEXT_CYCLE"


class ChainPlace(IntEnum):
    """The flags of a PIP, which are its place in a chain that one feature configures."""

    NONE = 0
    START = 1
    MIDDLE = 2
    END = 3


def register_cell(suffix: str) -> RegisterCell:
    """Return the ``LUTFF`` cell with the pins that the letters of *suffix* name."""
    ports = {"CLK": "CLK", "O": "O"}
    ties: dict[str, bool] = {}
    if "E" in suffix:
        ports["E"] = "EN"
    else:
        ties["EN"] = True
    if suffix.endswith("R"):
        ports["R"] = "SR"
    elif suffix.endswith("SS"):
        ports["S"] = "SR"
    else:
        ties["SR"] = False
    return RegisterCell(
        cell_type=f"LUTFF_{suffix}" if suffix else "LUTFF",
        data="D",
        ports=ports,
        ties=ties,
        settings={"SET_NORESET": True} if suffix.endswith("SS") else {},
    )


LOGIC_CELL = LogicCell(
    bel_type="FABULOUS_LC",
    inputs=["I0", "I1", "I2", "I3"],
    output="O",
    register="FF",
    optional_pins=[
        OptionalPin(pin="CLK", parameter="FF", set=True),
        OptionalPin(pin="EN", parameter="FF", set=True),
        OptionalPin(pin="SR", parameter="FF", set=True),
        OptionalPin(pin="I0", parameter="I0mux", set=False),
        OptionalPin(pin="Ci", parameter="I0mux", set=True, output="Co"),
    ],
    timing_suffixes={"FF": "_FF", "I0mux": "_I0MUX"},
    tables=[
        *(TableCell(cell_type=f"LUT{inputs}", inputs=inputs) for inputs in range(1, 5)),
        TableCell(
            cell_type="LUT4_HA",
            inputs=4,
            settings={"I0mux": True},
            parameters={"I0MUX": "I0mux"},
        ),
    ],
    registers=[register_cell(suffix) for suffix in ("", "E", "SR", "SS", "ESR", "ESS")],
    configured=[
        ConfiguredCell(cell_type=cell_type, ports={"UserCLK": "CLK"})
        for cell_type in ("LUT4c_frame_config", "LUT4c_frame_config_dffesr")
    ],
    reserved_prefix="LUT",
)
"""The LUT4 with a register and a carry, and the cells of FABulous's Yosys flow."""


def pip_chains(tile_type: ChipTileType) -> dict[ChainPlace, list[int]]:
    places: dict[ChainPlace, list[int]] = {place: [] for place in ChainPlace}
    for index, pip in enumerate(tile_type.pips):
        if pip.flags not in ChainPlace:
            raise DeviceSectionError(
                f"PIP {index} of tile type {tile_type.name} has flags {pip.flags}, and the "
                "flags are 0 to 3. Generate the chip database again."
            )
        places[ChainPlace(pip.flags)].append(index)
    return places


def check_contexts(tile_type: ChipTileType, *, contexts: int) -> None:
    """Check that the BELs of each context are at the z that the context gives them."""
    bels = [bel for bel in tile_type.bels if bel.z >= 0]
    per_context = max(len(bels) // contexts, 1)
    for bel in bels:
        if bel.extra[0] != bel.z // per_context:
            raise DeviceSectionError(
                f"BEL {bel.name} of tile type {tile_type.name} is in context {bel.extra[0]}, "
                f"and its z {bel.z} belongs to context {bel.z // per_context}. Generate the "
                "chip database again."
            )


def device_section(chip_data: bytes) -> DeviceSection:
    """Return the facts of a `FABulous` chip database."""
    chip = read_chip_data(chip_data, chip_words=1, bel_words=1)
    if chip.uarch != UARCH:
        raise DeviceSectionError(
            f"The chip database is of the architecture {chip.uarch}. "
            f"Give one of the architecture {UARCH}."
        )
    if not chip.extra:
        raise DeviceSectionError(
            "The chip database does not give its number of contexts. "
            "Generate it with FABulous's himbaechel_db exporter."
        )
    [contexts] = chip.extra
    tile_types = []
    for index, tile_type in enumerate(chip.tile_types):
        check_contexts(tile_type, contexts=contexts)
        places = pip_chains(tile_type)
        if places[ChainPlace.END]:
            tile_types.append(
                DeviceTileType(
                    chip_type=index,
                    chain_starts=places[ChainPlace.START],
                    chain_middles=places[ChainPlace.MIDDLE],
                    chain_ends=places[ChainPlace.END],
                )
            )
    bel_types = {bel.bel_type for tile in chip.tile_types for bel in tile.bels}
    return DeviceSection(
        logic_cells=[LOGIC_CELL] if LOGIC_CELL.bel_type in bel_types else [],
        sparse_switches=True,
        contexts=Contexts(count=contexts, crossing_wire_type=NEXT_CONTEXT_WIRES)
        if contexts > 1
        else None,
        tile_types=tile_types,
    )


if __name__ == "__main__":
    run(device_section, description=__doc__)
