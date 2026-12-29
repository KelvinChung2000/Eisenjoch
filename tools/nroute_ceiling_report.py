import sys
from pathlib import Path

import polars as pl  # ty: ignore[import-not-found]

QUANTILES = (0.5, 0.9, 0.99)
HEURISTICS = ("Current", "Manhattan", "Exact")


def quantile_row(frame: pl.DataFrame, column: str) -> str:
    values = frame[column]
    parts = [f"p{int(q * 100)}={values.quantile(q, 'nearest'):.4g}" for q in QUANTILES]
    return f"  {column}: n={values.len()} mean={values.mean():.4g} " + " ".join(parts)


def report(ceiling: pl.DataFrame) -> None:
    print(
        f"gate 1: admissibility pairs={ceiling['admissibility_checks'].sum()} "
        f"consistency edges={ceiling['consistency_checks'].sum()} violations=0 (asserted in-run)"
    )
    print(
        f"gate 2: searches at the exact optimum={ceiling.height} of {ceiling.height} (asserted in-run)"
    )
    for (iteration,), searches in ceiling.sort("iteration").group_by(
        "iteration", maintain_order=True
    ):
        cost_differs = searches.filter(
            pl.col("cost_Current") != pl.col("cost_Manhattan")
        ).height
        path_differs = searches.filter(
            pl.col("path_Current") != pl.col("path_Manhattan")
        ).height
        print(f"## iteration {iteration}, {searches.height} sampled searches")
        print(f"  cost differs from Manhattan rerun: {cost_differs}")
        print(
            f"  equal cost, other path than Manhattan rerun: {path_differs - cost_differs}"
        )
        frame = searches.with_columns(
            [
                (pl.col("pops_Manhattan") / pl.col(f"pops_{h}")).alias(
                    f"manhattan_over_{h}"
                )
                for h in ("Current", "Exact")
            ]
        )
        for column in [
            "path_pips",
            *(f"pops_{h}" for h in HEURISTICS),
            "manhattan_over_Current",
            "manhattan_over_Exact",
        ]:
            print(quantile_row(frame, column))
        totals = {h: frame[f"pops_{h}"].sum() for h in HEURISTICS}
        print("  total pops: " + " ".join(f"{h}={v}" for h, v in totals.items()))


if __name__ == "__main__":
    report(pl.read_csv(Path(sys.argv[1]) / "ceiling.csv"))
