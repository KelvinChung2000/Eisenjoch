import json
import lzma
from pathlib import Path

import pytest
from typer.testing import CliRunner

from eisenjoch.fasm_names_cli import app

_FABULOUS = Path(__file__).parents[3] / "crates/himbaechel-fixtures/data/fabulous"
_TRAILER = 16


@pytest.fixture
def named() -> bytes:
    return lzma.decompress((_FABULOUS / "demo.bin.xz").read_bytes())


@pytest.fixture
def chipdb(tmp_path: Path, named: bytes) -> Path:
    """Return the chip database that FABulous exported, without section and padding."""
    length = int.from_bytes(named[-_TRAILER : -_TRAILER // 2], "little")
    path = tmp_path / "chipdb.bin"
    path.write_bytes(named[: -_TRAILER - length].rstrip(b"\0") + b"\0")
    return path


@pytest.fixture
def names(tmp_path: Path) -> Path:
    path = tmp_path / "fasm-names.json"
    path.write_bytes(lzma.decompress((_FABULOUS / "fasm-names.json.xz").read_bytes()))
    return path


def test_names_of_a_fabulous_fabric_are_added(
    chipdb: Path, names: Path, named: bytes, tmp_path: Path
) -> None:
    output = tmp_path / "named.bin"
    result = CliRunner().invoke(
        app, ["--chipdb", str(chipdb), "--names", str(names), "--output", str(output)]
    )
    assert result.exit_code == 0, result.output
    assert output.read_bytes() == named


def test_names_of_another_chip_database_are_rejected(
    chipdb: Path, names: Path, tmp_path: Path
) -> None:
    file = json.loads(names.read_text())
    names.write_text(json.dumps(file | {"chipdb_sha256": "0" * 64}))
    output = tmp_path / "named.bin"
    result = CliRunner().invoke(
        app, ["--chipdb", str(chipdb), "--names", str(names), "--output", str(output)]
    )
    assert result.exit_code == 1
    assert "Use the two files of one export" in result.output
    assert not output.exists()
