from typing import TYPE_CHECKING

import pytest

from chip_database.measure_clock_skew import (
    Check,
    ClockPath,
    Site,
    SiteKind,
    read_paths,
    skew_table,
)

if TYPE_CHECKING:
    from pathlib import Path


def site(name: str, x: int, region: str) -> Site:
    return Site(name=name, kind=SiteKind.SLICEL, x=x, y=1, region=region)


WEST = site("west", 2, "W")
WEST_PAIR = site("west_pair", 2, "W")
EAST = site("east", 8, "E")


def path(
    check: Check,
    launch: Site,
    capture: Site,
    launch_ps: int,
    capture_ps: int,
    credit: int,
) -> ClockPath:
    return ClockPath(
        check=check,
        launch=launch,
        capture=capture,
        launch_ps=launch_ps,
        capture_ps=capture_ps,
        credit_ps=credit,
    )


def paths() -> list[ClockPath]:
    return [
        path(check, launch, capture, launch_ps, capture_ps, credit)
        for check in Check
        for launch, capture, launch_ps, capture_ps, credit in (
            (WEST, WEST_PAIR, 100, 90, 30),
            (WEST_PAIR, WEST, 110, 80, 40),
            (WEST, EAST, 100, 70, 5),
            (EAST, WEST, 120, 90, 6),
            (EAST, EAST, 120, 70, 50),
        )
    ]


def test_skew_table_is_pessimistic_over_the_sites_of_a_tile_and_a_region_pair() -> None:
    table = skew_table("part", [WEST, WEST_PAIR, EAST], paths())

    assert table["regions"] == ["E", "W"]
    assert table["credits_ps"]["setup"] == [[50, 6], [5, 30]]
    assert table["tiles"] == [
        {
            "x": 2,
            "y": 1,
            "region": 1,
            "launch_setup_ps": 110,
            "capture_setup_ps": 80,
            "launch_hold_ps": 100,
            "capture_hold_ps": 90,
        },
        {
            "x": 8,
            "y": 1,
            "region": 0,
            "launch_setup_ps": 120,
            "capture_setup_ps": 70,
            "launch_hold_ps": 120,
            "capture_hold_ps": 70,
        },
    ]


@pytest.mark.parametrize(
    ("launch", "capture", "message"),
    [
        pytest.param(EAST, WEST, "no setup path from E to W", id="region_pair"),
        pytest.param(EAST, None, "no setup path from E to E", id="launch_region"),
    ],
)
def test_skew_table_rejects_an_incomplete_measurement(
    launch: Site, capture: Site | None, message: str
) -> None:
    measured = [
        p
        for p in paths()
        if p.launch != launch or (capture is not None and p.capture != capture)
    ]
    with pytest.raises(ValueError, match=message):
        skew_table("part", [WEST, WEST_PAIR, EAST], measured)


def test_read_paths_converts_ns_and_takes_the_credit_magnitude(tmp_path: Path) -> None:
    report = tmp_path / "paths.csv"
    report.write_text(
        "check,launch,capture,launch_ns,capture_ns,credit_ns\n"
        "hold,s0/C,s1/D,0.101,0.092,-0.030\n"
    )
    assert read_paths(report, [WEST, EAST]) == [
        path(Check.HOLD, WEST, EAST, 101, 92, 30)
    ]
