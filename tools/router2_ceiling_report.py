import sys
from pathlib import Path

import polars as pl

QUANTILES = (0.5, 0.9, 0.99)
HEURISTICS = ("Current", "PruneOnly", "HopBound", "BaseCost", "Exact")


def quantile_row(frame: pl.DataFrame, column: str) -> str:
    values = frame[column]
    parts = [f"p{int(q * 100)}={values.quantile(q, 'nearest'):.4g}" for q in QUANTILES]
    return f"  {column}: n={values.len()} mean={values.mean():.4g} " + " ".join(parts)


def report(ceiling: pl.DataFrame) -> None:
    for (iteration,), frame in ceiling.sort("iteration").group_by("iteration", maintain_order=True):
        print(f"## iteration {iteration}, {frame.height} sampled searches")
        frame = frame.with_columns(
            [(pl.col("pops_Current") / pl.col(f"pops_{h}")).alias(f"ratio_{h}") for h in HEURISTICS[1:]]
            + [(pl.col("pops_Exact") / (pl.col("path_pips") + 1)).alias("exact_over_path")]
        )
        for column in ["path_pips", "cost", *(f"pops_{h}" for h in HEURISTICS)]:
            print(quantile_row(frame, column))
        for h in HEURISTICS[1:]:
            print(quantile_row(frame, f"ratio_{h}"))
        print(quantile_row(frame, "exact_over_path"))
        for column in ("settled_exact", "settled_base_cost", "settled_hops", "base_cost_within_path_cost"):
            print(quantile_row(frame, column))
        totals = {h: frame[f"pops_{h}"].sum() for h in HEURISTICS}
        print("  total pops: " + " ".join(f"{h}={v}" for h, v in totals.items()))
        print(
            f"  total backward settled: base_cost={frame['settled_base_cost'].sum()} "
            f"within_path_cost={frame['base_cost_within_path_cost'].sum()}"
        )


if __name__ == "__main__":
    report(pl.read_csv(Path(sys.argv[1]) / "ceiling.csv"))
