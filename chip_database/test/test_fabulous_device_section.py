from pathlib import Path

import pytest
from eisenjoch.chipdb import DeviceDatabaseError, add_fabulous_device_section

FIXTURES = Path(__file__).parents[2] / "crates/eisenjoch/tests/fixtures"


@pytest.mark.parametrize("fixture", ["fabulous.bin", "fabulous_cgra.bin"])
def test_the_section_of_a_fixture_is_up_to_date(fixture: str) -> None:
    chip_data = (FIXTURES / fixture).read_bytes()
    assert add_fabulous_device_section(chip_data) == chip_data


def test_a_database_of_another_architecture_is_refused() -> None:
    chip_data = (FIXTURES / "example.bin").read_bytes()
    with pytest.raises(
        DeviceDatabaseError, match="Give one of the architecture FABulous"
    ):
        add_fabulous_device_section(chip_data)
