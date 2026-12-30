import json
from pathlib import Path
from typing import TYPE_CHECKING

import pytest
from typer.testing import CliRunner

from eisenjoch.cli import app

if TYPE_CHECKING:
    from click.testing import Result

FIXTURES = Path(__file__).parents[3] / "crates" / "eisenjoch" / "tests" / "fixtures"


def run(*flags: str) -> Result:
    chipdb = str(FIXTURES / "fabulous.bin")
    design = str(FIXTURES / "fabulous_two_flops.json")
    return CliRunner().invoke(app, ["--chipdb", chipdb, "--json", design, *flags])


@pytest.mark.parametrize(
    "flags",
    [
        pytest.param([], id="plain"),
        pytest.param(["--annotate-fasm"], id="annotated"),
        pytest.param(["--annotate-fasm", "--part", "eFPGA"], id="named_part"),
    ],
)
def test_annotations_are_written_on_request(tmp_path: Path, flags: list[str]) -> None:
    annotated = "--annotate-fasm" in flags
    fasm = tmp_path / "design.fasm"
    result = run("--fasm", str(fasm), *flags)
    assert result.exit_code == 0, result.output
    text = fasm.read_text()
    assert text.startswith('{ producer = "eisenjoch", version = "') == annotated
    assert ('part = "eFPGA"' in text) == annotated
    assert ("net = " in text) == annotated


@pytest.mark.parametrize(
    ("flags", "message"),
    [
        pytest.param(["--annotate-fasm"], "requires --fasm PATH", id="no_file"),
        pytest.param(
            ["--part", "eFPGA"], "requires --annotate-fasm", id="no_annotations"
        ),
        pytest.param(
            ["--fasm", "unwritten.fasm", "--annotate-fasm", "--part", "x"],
            "eFPGA",
            id="other_part",
        ),
    ],
)
def test_a_wrong_annotation_request_exits_1(flags: list[str], message: str) -> None:
    result = run(*flags)
    assert result.exit_code == 1, result.output
    assert message in result.output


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
    result = run(
        "--freq", str(freq_mhz), "--fasm", str(fasm), "--report", str(report), *flags
    )
    assert result.exit_code == exit_code, result.output
    assert fasm.exists() == (exit_code == 0)
    assert report.exists()


def test_a_clock_skew_table_of_another_part_exits_1(tmp_path: Path) -> None:
    table = tmp_path / "skew.json"
    table.write_text(
        json.dumps(
            {
                "part": "other",
                "clock_buffer": "BUFG",
                "regions": ["all"],
                "credits_ps": {"setup": [[0]], "hold": [[0]]},
                "tiles": [],
            }
        )
    )
    result = run("--clock-skew", str(table))
    assert result.exit_code == 1
    assert "measured on part 'other'" in result.output


def test_a_failed_checkpoint_save_exits_1(tmp_path: Path) -> None:
    checkpoint = tmp_path / "missing" / "design.ckpt"
    result = run("--save-checkpoint", str(checkpoint))
    assert result.exit_code == 1, result.output
    assert "Error saving checkpoint" in result.output


@pytest.mark.parametrize(
    "option",
    [
        "--package",
        "--speed",
        "--debug",
        "--vopt",
        "--packer-plugin",
        "--placer-plugin",
        "--router-plugin",
    ],
)
def test_an_option_that_has_no_effect_is_rejected(option: str) -> None:
    result = run(option, "x")
    assert result.exit_code == 2, result.output
    assert "No such option" in result.output


def placement(netlist: Path) -> dict[str, str]:
    modules = json.loads(netlist.read_text())["modules"].values()
    return {
        name: cell["attributes"]["NEXTPNR_BEL"]
        for module in modules
        for name, cell in module["cells"].items()
    }


@pytest.mark.parametrize("suffix", ["json", "mlir"])
def test_place_and_then_route_keeps_the_placement_of_the_whole_flow(
    tmp_path: Path, suffix: str
) -> None:
    whole, placed, split, fasm = (
        tmp_path / name
        for name in ("whole.json", f"placed.{suffix}", "split.json", "design.fasm")
    )
    assert run("--write", str(whole)).exit_code == 0
    chipdb = ["--chipdb", str(FIXTURES / "fabulous.bin")]
    design = str(FIXTURES / "fabulous_two_flops.json")
    for stage in (
        ["place", design, *chipdb, "-o", str(placed)],
        ["route", str(placed), *chipdb, "-o", str(split), "--fasm", str(fasm)],
    ):
        result = CliRunner().invoke(app, stage)
        assert result.exit_code == 0, result.output
    assert placement(split) == placement(whole)
    assert fasm.read_text()


def test_an_option_before_the_stage_exits_1() -> None:
    result = run("route", "placed.json")
    assert result.exit_code == 1, result.output
    assert "stands before `route`" in result.output
