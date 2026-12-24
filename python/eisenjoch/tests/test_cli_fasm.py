from pathlib import Path

import pytest
from click.testing import Result
from eisenjoch.cli import app
from typer.testing import CliRunner

FIXTURES = Path(__file__).parents[3] / "crates" / "eisenjoch" / "tests" / "fixtures"


def run(*flags: str) -> Result:
    chipdb = str(FIXTURES / "fabulous.bin")
    design = str(FIXTURES / "fabulous_two_flops.json")
    return CliRunner().invoke(app, ["--chipdb", chipdb, "--json", design, *flags])


@pytest.mark.parametrize(
    ("flags", "annotated"),
    [
        pytest.param([], False, id="plain"),
        pytest.param(["--annotate-fasm"], True, id="annotated"),
        pytest.param(["--annotate-fasm", "--part", "eFPGA"], True, id="named_part"),
    ],
)
def test_annotations_are_written_on_request(
    tmp_path: Path, flags: list[str], annotated: bool
) -> None:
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
