from typing import TYPE_CHECKING

import pytest
from himbaechel_dbgen.chip import PinType

from chip_database.xc7_sites import (
    bel_types_of,
    logical_pin_names,
    pin_direction,
    site_pin_section,
)

if TYPE_CHECKING:
    from pytest_mock import MockerFixture


@pytest.mark.parametrize(
    ("site_type", "pin", "direction"),
    [
        ("DSP48E1", "A[0]", PinType.INPUT),
        ("DSP48E1", "P[47]", PinType.OUTPUT),
        ("DSP48E1", "PCOUT[0]", PinType.OUTPUT),
        ("RAMB36E1", "CLKARDCLK", PinType.INPUT),
        ("RAMB36E1", "DOADO[0]", PinType.OUTPUT),
        ("RAMB18E1", "CASCADEOUTA", PinType.OUTPUT),
    ],
)
def test_pin_directions(site_type: str, pin: str, direction: PinType) -> None:
    assert pin_direction(site_type, pin) == direction


@pytest.mark.parametrize(
    ("site_type", "bel_types"),
    [
        ("DSP48E1", ("DSP48E1",)),
        ("RAMB36E1", ("RAMB36E1",)),
        ("RAMBFIFO36E1", ("RAMBFIFO36E1", "RAMB36E1", "FIFO36E1")),
        ("RAMB18E1", ("RAMB18E1", "FIFO18E1")),
        ("FIFO18E1", ("RAMB18E1", "FIFO18E1")),
    ],
)
def test_bram_sites_answer_to_the_names_of_netlists(
    site_type: str, bel_types: tuple[str, ...]
) -> None:
    assert bel_types_of(site_type) == bel_types


@pytest.mark.parametrize(
    ("pin", "names"),
    [
        ("A17", ["A17", "A[17]"]),
        ("DOADO3", ["DOADO3", "DOADO[3]"]),
        ("ADDRARDADDRL5", ["ADDRARDADDRL5", "ADDRARDADDR[5]", "ADDRARDADDRL[5]"]),
        ("CLKOUT0", ["CLKOUT0"]),
    ],
)
def test_vector_pins_also_have_bracketed_names(pin: str, names: list[str]) -> None:
    assert logical_pin_names(pin) == names


@pytest.mark.parametrize(
    ("bel_types", "clock_buffers"),
    [(["LUT6", "BUFG"], ["BUFG"]), (["LUT6"], [])],
)
def test_the_section_names_the_clock_buffers_that_the_chip_has(
    mocker: MockerFixture, bel_types: list[str], clock_buffers: list[str]
) -> None:
    bels = [mocker.Mock(bel_type=bel_type) for bel_type in bel_types]
    chip = mocker.Mock(tile_types=[mocker.Mock(bels=bels)])
    mocker.patch("chip_database.xc7_sites.read_chip_data", return_value=chip)
    assert site_pin_section(b"").clock_buffers == clock_buffers
