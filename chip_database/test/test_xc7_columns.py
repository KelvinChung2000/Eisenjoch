from itertools import product

from chip_database.gen_xc7_columns import (
    ColumnPlan,
    CompositeSpec,
    Member,
    solve_paper_scale,
    solve_standard_scale,
)
from chip_database.prjxray import GridTile


def test_paper_solver_matches_lut_bram_dsp_and_documents_dff_rounding() -> None:
    plan = solve_paper_scale()
    assert plan == ColumnPlan(height=223, n_clb=302, n_bram=4, n_dsp=2)
    assert plan.capacity == {
        "LUT6": 538768,
        "DFF": 1077536,
        "BRAM18E1": 1784,
        "DSP48E1": 892,
    }


def test_standard_solver_matches_base_resource_counts_near_base_height() -> None:
    tilegrid = {
        f"{tile_type}{i}": GridTile(
            grid_x=i % 115, grid_y=first_row + i // 115, type=tile_type
        )
        for tile_type, count, first_row in (
            ("CLBLL_L", 4075, 0),
            ("BRAM_L", 75, 80),
            ("DSP_L", 60, 90),
            ("NULL", 1, 156),
        )
        for i in range(count)
    }
    plan = solve_standard_scale(tilegrid)
    assert plan == ColumnPlan(height=75, n_clb=55, n_bram=1, n_dsp=1)
    assert plan.capacity == {
        "LUT6": 33000,
        "DFF": 66000,
        "BRAM18E1": 150,
        "DSP48E1": 150,
    }


def test_the_grid_uses_shared_type_names_and_has_no_null_column() -> None:
    plan = solve_paper_scale()
    layout, grid = plan.layout(), plan.grid()
    types = set(grid.types.values())

    assert [layout.count(kind) for kind in ("CLB", "BRAM", "DSP")] == [302, 4, 2]
    assert {"CLB", "BRAM", "DSP", "NULL", "IOB_W", "IOB_E", "CLK_BUFG"} <= types
    assert not any(tile_type.startswith("X") for tile_type in types)
    assert set(grid.types) == set(product(range(grid.width), range(grid.height)))
    for x in range(grid.width):
        assert {grid.types[x, y] for y in range(grid.height)} != {"NULL"}


def test_composite_spec_members_are_value_objects() -> None:
    spec = CompositeSpec("CLB", (Member("CLBLL_L", 0), Member("INT_L", 1)))
    assert spec.name == "CLB"
    assert spec.members[1].tile_type == "INT_L"
