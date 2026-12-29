from typing import TYPE_CHECKING

import pytest
import run_benchmarks as rb
import typer
from typer.testing import CliRunner

if TYPE_CHECKING:
    from pathlib import Path

    from pytest_mock import MockerFixture

SYNTHESISED = rb.BenchmarkResult(
    status="synth_ok", luts=1, dffs=1, ios=1, synth_time=0.0
)


def run(*args: str) -> int:
    app = typer.Typer()
    app.command()(rb.main)
    return CliRunner().invoke(app, ["--benchmarks", "sha", *args]).exit_code


@pytest.fixture(autouse=True)
def output_dir(tmp_path: Path, mocker: MockerFixture) -> None:
    mocker.patch.object(rb, "OUTPUT_DIR", tmp_path)


@pytest.mark.parametrize(
    ("args", "stage", "exit_code"),
    [
        ((), None, 0),
        (("--synth-only",), None, 0),
        ((), "synthesize", 1),
        (("--synth-only",), "synthesize", 1),
        ((), "generate_chipdb", 1),
        ((), "run_pnr", 1),
    ],
)
def test_exit_code_tells_whether_every_benchmark_passed(
    args: tuple[str, ...], stage: str | None, exit_code: int, mocker: MockerFixture
) -> None:
    mocker.patch.object(rb, "synthesize", side_effect=lambda *_: SYNTHESISED.copy())
    mocker.patch.object(rb, "generate_chipdb")
    mocker.patch.object(rb, "run_pnr", side_effect=finish_pnr)
    if stage is not None:
        mocker.patch.object(rb, stage, side_effect=RuntimeError("broken"))
    assert run(*args) == exit_code


def finish_pnr(*_: Path, result: rb.BenchmarkResult, **_options: str) -> bool:
    result.update(
        pack_time=0.0, place_time=0.0, route_time=0.0, total_time=0.0, fmax_mhz=None
    )
    return True


@pytest.mark.parametrize(
    ("size", "generated"), [("20x30", "20x30"), ("20X30", "20x30"), ("40", "40x40")]
)
def test_size_sets_both_sides_of_the_grid(
    size: str, generated: str, mocker: MockerFixture
) -> None:
    mocker.patch.object(rb, "synthesize", side_effect=lambda *_: SYNTHESISED.copy())
    mocker.patch.object(rb, "run_pnr", side_effect=finish_pnr)
    run_tool = mocker.patch.object(rb, "run_tool", side_effect=RuntimeError("stop"))
    run("--size", size)
    assert run_tool.call_args.args[0][-2:] == ["--size", generated]


@pytest.mark.parametrize("size", ["", "x30", "20x30x40", "wide", "20x-3"])
def test_a_malformed_size_is_rejected(size: str) -> None:
    assert run("--size", size) == 2
