import json
from pathlib import Path

import pytest
from eisenjoch.cli import app
from typer.testing import CliRunner

FIXTURES = Path(__file__).parents[3] / "crates" / "eisenjoch" / "tests" / "fixtures"


@pytest.mark.parametrize(
    ("freq_mhz", "flags", "exit_code"),
    [
        pytest.param(25, [], 0, id="met"),
        pytest.param(100_000, [], 1, id="failing"),
        pytest.param(100_000, ["--timing-allow-fail"], 0, id="failing_but_allowed"),
    ],
)
def test_failed_timing_exits_1_without_fasm(
    tmp_path: Path, freq_mhz: int, flags: list[str], exit_code: int
) -> None:
    fasm = tmp_path / "design.fasm"
    report = tmp_path / "report.json"
    result = CliRunner().invoke(
        app,
        [
            "--chipdb",
            str(FIXTURES / "fabulous.bin"),
            "--json",
            str(FIXTURES / "fabulous_two_flops.json"),
            "--freq",
            str(freq_mhz),
            "--fasm",
            str(fasm),
            "--report",
            str(report),
            *flags,
        ],
    )
    assert result.exit_code == exit_code, result.output
    assert fasm.exists() == (exit_code == 0)
    assert report.exists()


def test_a_clock_skew_table_of_another_part_exits_1(tmp_path: Path) -> None:
    table = tmp_path / "skew.json"
    credits = {"setup": [[0]], "hold": [[0]]}
    table.write_text(
        json.dumps(
            {
                "part": "other",
                "clock_buffer": "BUFG",
                "regions": ["all"],
                "credits_ps": credits,
                "tiles": [],
            }
        )
    )
    result = CliRunner().invoke(
        app,
        [
            "--chipdb",
            str(FIXTURES / "fabulous.bin"),
            "--json",
            str(FIXTURES / "fabulous_two_flops.json"),
            "--clock-skew",
            str(table),
        ],
    )
    assert result.exit_code == 1
    assert "measured on part 'other'" in result.output
