import io
import json
import tarfile
from typing import TYPE_CHECKING

import ispd_benchmarks as ib
import pytest

if TYPE_CHECKING:
    from pathlib import Path

Y2016, Y2017 = ib.Year.Y2016, ib.Year.Y2017
KINDS = ("nodes", "nets", "wts", "pl", "scl", "shapes", "lib")
AUX = "RowBasedPlacement : " + " ".join(f"design.{kind}" for kind in KINDS) + "\n"
README = "half-column-start-column: 12\nClock region count: 8\nignored-key: abc\n"


@pytest.fixture
def root(tmp_path: Path) -> Path:
    ib.ensure_layout(tmp_path)
    return tmp_path


def write_archive(path: Path, files: dict[str, str]) -> None:
    with tarfile.open(path, "w:gz") as tar:
        for name, text in files.items():
            member = tarfile.TarInfo(f"clk_design1/{name}")
            member.size = len(text)
            tar.addfile(member, io.BytesIO(text.encode()))


def test_parse_aux_collects_bookshelf_references(tmp_path: Path) -> None:
    aux = tmp_path / "design.aux"
    aux.write_text(AUX)
    assert ib.parse_aux(aux) == [f"design.{kind}" for kind in KINDS]


def test_summarize_placement_counts_fixed_entries(tmp_path: Path) -> None:
    pl = tmp_path / "design.pl"
    pl.write_text("# header\ninst0 1 2 0\ninst1 5 6 1 /FIXED\ninst2 4 3 2 : FIXED")
    assert ib.summarize_placement(pl) == {
        "num_entries": 3,
        "fixed_count": 2,
        "min_x": 1,
        "min_y": 2,
        "max_x": 5,
        "max_y": 6,
    }


def test_parse_clock_metadata_extracts_2017_keys(tmp_path: Path) -> None:
    readme = tmp_path / "README"
    readme.write_text(README)
    assert ib.parse_clock_metadata(readme) == {
        "half_column_start_column": [12],
        "clock_region_count": [8],
    }


def test_import_generates_manifest_and_index(root: Path) -> None:
    write_archive(
        ib.archive_path(root, Y2017, "clk_design1"),
        {
            "design.aux": AUX,
            "design.nodes": "NumNodes : 3\nNumTerminals : 1\ninst0 LUT\ninst1 FF\nio0 IBUF terminal\n",
            "design.nets": "NumNets : 2\nNumPins : 4\nNetDegree : 2 net0\ninst0 O\ninst1 I\nNetDegree : 2 net1\nio0 O\ninst0 I\n",
            "design.pl": "io0 0 0 0 /FIXED\ninst0 4 5 2\ninst1 4 5 3\n",
            "design.scl": "SITE SLICE\nRESOURCES LUT FF\nSITEMAP 0 0 SLICE\nWIDTH 10\nHEIGHT 20\n",
            "design.wts": "net0 1\n",
            "design.shapes": "shape0\n",
            "design.lib": "CELL LUT\n",
            "README": README,
        },
    )

    manifest = ib.import_benchmark(root, Y2017, "clk_design1", force=True)
    ib.write_index(root)

    assert manifest.bookshelf["placement"]["fixed_count"] == 1
    assert manifest.clock_metadata["half_column_start_column"] == [12]
    assert ib.Manifest.load(ib.manifest_path(root, Y2017, "clk_design1")) == manifest
    [entry] = json.loads(ib.index_path(root).read_text())["benchmarks"]
    assert entry["name"] == "clk_design1"
    assert entry["errors"] == []


def test_inspect_detects_missing_required_files(root: Path) -> None:
    dataset = ib.extracted_path(root, Y2016, "FPGA01")
    dataset.mkdir()
    for name, text in {
        "aux": AUX,
        "nodes": "NumNodes : 1\nNumTerminals : 0\ninst0 LUT\n",
        "pl": "inst0 1 2 0\n",
        "scl": "SITE SLICE\n",
        "wts": "net0 1\n",
        "shapes": "shape0\n",
        "lib": "CELL LUT\n",
    }.items():
        (dataset / f"design.{name}").write_text(text)

    manifest = ib.inspect_benchmark(root, Y2016, "FPGA01")

    assert "missing required file: nets" in manifest.validation.errors
