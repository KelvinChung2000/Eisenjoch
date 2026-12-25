from pathlib import Path
from typing import TYPE_CHECKING

import pytest

from chip_database import gen_xc7
from chip_database.gen_xc7_columns import ColumnPlan, CompositeSpec, Member
from chip_database.gen_xc7_hybrid import Fabric
from chip_database.prjxray import GridTile, TileConnection

if TYPE_CHECKING:
    from pytest_mock import MockerFixture


@pytest.mark.parametrize(
    ("variant", "solver", "name", "device"),
    [
        ("standard", "solve_standard_scale", "xc7_standard", "XC7_STANDARD"),
        ("large", "solve_paper_scale", "xc7_large", "XC7_LARGE"),
    ],
)
def test_each_variant_generates_its_composite_grid(
    mocker: MockerFixture, variant: str, solver: str, name: str, device: str
) -> None:
    plan = ColumnPlan(height=4, n_clb=2, n_bram=1, n_dsp=1)
    specs = [CompositeSpec("CLB", (Member("CLBLL_L", 0),))]
    tileconn = [TileConnection("A", "B", 1, 0, [])]
    tilegrid = {"T": GridTile(grid_x=0, grid_y=0, type="CLBLL_L")}
    mocker.patch.object(gen_xc7, "load_tilegrid", return_value=tilegrid)
    mocker.patch.object(gen_xc7, "load_tileconn", return_value=tileconn)
    mocker.patch.object(gen_xc7, "discover_composites", return_value=specs)
    mocker.patch.object(gen_xc7, solver, return_value=plan)
    generate = mocker.patch.object(gen_xc7, "generate_xc7_hybrid")

    gen_xc7.generate(
        Path("out.bba"),
        xray=Path("/xray"),
        tilegrid=Path("/tilegrid.json"),
        tileconn=Path("/tileconn.json"),
        variant=variant,
    )

    generate.assert_called_once_with(
        Path("out.bba"),
        Path("/xray"),
        Fabric(
            name=name,
            device=device,
            grid=plan.grid(),
            tileconn=tileconn,
            composites=specs,
            include_bufg=True,
        ),
    )
