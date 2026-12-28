from typing import TYPE_CHECKING

import pytest
import run_ispd_benchmarks as rib
from ispd_benchmarks import Manifest, Validation
from run_benchmarks import Grid

if TYPE_CHECKING:
    from pathlib import Path

LIB = """CELL LUT_A
PIN A INPUT
PIN B INPUT
PIN Y OUTPUT
END CELL
CELL FDRE
PIN D INPUT
PIN Q OUTPUT
PIN C INPUT CLOCK
END CELL
CELL IBUF
PIN O OUTPUT
END CELL
CELL OBUF
PIN I INPUT
END CELL
"""
NODES = "ibuf0 IBUF terminal\nlut0 LUT_A\nff0 FDRE\nobuf0 OBUF terminal\n"
NETS = """NumNets : 3
NumPins : 6
NetDegree : 2 net_in
ibuf0 O
lut0 A
NetDegree : 2 net_lut_ff
lut0 Y
ff0 D
NetDegree : 2 net_out
ff0 Q
obuf0 I
NetDegree : 1 clk_net
ff0 C
"""
DSP_CELL = "CELL DSP48E2\nPIN A INPUT\nPIN P OUTPUT\nEND CELL\n"


@pytest.fixture
def manifest(tmp_path: Path) -> Manifest:
    texts = {
        "lib": LIB,
        "nodes": NODES,
        "nets": NETS,
        "pl": "ibuf0 0 0 0 /FIXED\nobuf0 1 0 0 /FIXED",
    }
    for kind, text in texts.items():
        (tmp_path / f"design.{kind}").write_text(text)
    return Manifest(
        year="2016",
        name="FPGA01",
        archive_name="FPGA01.tar.gz",
        source_url="",
        dataset_root=".",
        files={kind: f"design.{kind}" for kind in texts},
        bookshelf={},
        clock_metadata={},
        validation=Validation(errors=[], warnings=[]),
    )


def test_convert_to_yosys(manifest: Manifest, tmp_path: Path) -> None:
    design, meta = rib.convert_to_yosys(manifest, tmp_path)

    module = design["modules"]["top"]
    assert module["ports"]["ibuf0"]["direction"] == "input"
    assert module["ports"]["obuf0"]["direction"] == "output"
    assert module["cells"]["lut0"]["type"] == "LUT6"
    assert module["cells"]["ff0"]["type"] == "DFF"
    assert meta["fixed_port_names"] == ["ibuf0", "obuf0"]
    assert meta["unsupported_masters"] == []


def test_pick_grid_uses_converted_counts() -> None:
    meta = {"cell_counts": {"LUT6": 10, "DFF": 8}, "port_count": 4}
    assert rib.pick_grid(meta) == Grid(30, 30)


def test_convert_reports_unsupported_masters(
    manifest: Manifest, tmp_path: Path
) -> None:
    (tmp_path / "design.lib").write_text(LIB + DSP_CELL)
    (tmp_path / "design.nodes").write_text(NODES + "dsp0 DSP48E2\n")
    (tmp_path / "design.nets").write_text(NETS + "NetDegree : 1 net_dsp\ndsp0 A\n")

    _, meta = rib.convert_to_yosys(manifest, tmp_path)
    assert "DSP48E2" in meta["unsupported_masters"]
