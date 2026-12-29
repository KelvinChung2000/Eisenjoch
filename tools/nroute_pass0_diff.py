import sys
from pathlib import Path

import polars as pl  # ty: ignore[import-not-found]

KEY = ["net", "sink", "source_digest"]
QUANTILES = (0.5, 0.9, 0.99)


def pass0(run: Path) -> pl.DataFrame:
    frame = (
        pl.read_csv(run / "searches.csv")
        .filter(pl.col("iteration") == 0)
        .with_row_index("order")
    )
    if frame.select(KEY).is_duplicated().any():
        raise ValueError(
            f"{run}: pass-0 search key is not unique. Profile the run again."
        )
    return frame


def quantile_shift(joined: pl.DataFrame, column: str) -> str:
    parts = [
        f"p{int(q * 100)} {joined[column].quantile(q, 'nearest'):.6g}->{joined[f'{column}_other'].quantile(q, 'nearest'):.6g}"
        for q in QUANTILES
    ]
    return (
        f"{column}: total {joined[column].sum()}->{joined[f'{column}_other'].sum()} "
        + " ".join(parts)
    )


def report(base: pl.DataFrame, other: pl.DataFrame) -> None:
    joined = base.join(
        other.select([*KEY, "reached_cost", "path_digest", "pops", "pushes", "ns"]),
        on=KEY,
        how="left",
        suffix="_other",
    )
    matched = joined.filter(pl.col("path_digest_other").is_not_null())
    unmatched = joined.filter(pl.col("path_digest_other").is_null())
    cost_differs = matched.filter(
        pl.col("reached_cost") != pl.col("reached_cost_other")
    ).height
    flipped = matched.filter(pl.col("path_digest") != pl.col("path_digest_other"))
    unmatched_nets = set(unmatched["net"])
    first_search_unmatched = (
        base.sort("order")
        .group_by("net", maintain_order=True)
        .first()
        .join(unmatched.select(["net", "sink"]), on=["net", "sink"])
        .height
    )
    print(
        f"pass-0 searches={base.height} matched={matched.height} unmatched={unmatched.height}"
    )
    print(
        f"matched: cost differs={cost_differs} equal cost other path={flipped.height - cost_differs}"
    )
    print(
        f"unmatched nets={len(unmatched_nets)} with a matched tie flip={len(unmatched_nets & set(flipped['net']))} "
        f"first search unmatched={first_search_unmatched}"
    )
    for column in ("pops", "pushes", "ns"):
        print(quantile_shift(matched, column))


if __name__ == "__main__":
    report(pass0(Path(sys.argv[1])), pass0(Path(sys.argv[2])))
