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
