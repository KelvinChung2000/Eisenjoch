import re
import sys
from collections import Counter
from pathlib import Path

import numpy as np  # ty: ignore[import-not-found]
import polars as pl  # ty: ignore[import-not-found]

QUANTILES = (0.5, 0.9, 0.99)

KERNEL_FRAMES = {
    "wire_penalty": "cost: negotiation wire_cost",
    "wire_cost": "cost: negotiation wire_cost",
    "is_blocked": "cost: is_blocked (wire_binding)",
    "wire_binding": "cost: is_blocked (wire_binding)",
    "pip_cost": "cost: pip delay",
    "default_pip_cost": "cost: pip delay",
    "heuristic": "heuristic",
    "estimate_delay": "heuristic",
    "contains_tile": "region: contains_tile",
    "pip_dst_wire": "graph: pip_dst_wire canonicalisation",
    "pip_dst_tile_wire": "graph: pip_dst_wire canonicalisation",
    "update_step": "visited map (VisitState)",
    "score": "visited map (VisitState)",
    "insert_source": "visited map (VisitState)",
    "push": "heap (BinaryHeap)",
    "pop": "heap (BinaryHeap)",
    "insert": "expanded set (FxHashSet)",
    "reconstruct_path": "path reconstruction",
    "into_trace_visited": "allocation and drop",
    "with_capacity": "allocation and drop",
    "with_capacity_and_hasher": "allocation and drop",
    "drop_in_place": "allocation and drop",
    "build_search_region": "kernel: setup",
    "min": "kernel: setup",
}

WALK_FRAMES = {
    "pips_downhill_cb",
    "node_members_cb",
    "node_wires_cb",
    "{closure#0}",
    "wire_info",
    "get",
    "read",
    "read_unaligned",
}

OUTSIDE_FRAMES = {
    "profiled_search": "profiling overhead",
    "begin_iteration": "profiling overhead",
    "plan_wires": "outside kernel: negotiation bookkeeping",
    "add_wire_usage": "outside kernel: negotiation bookkeeping",
    "remove_wire_usage": "outside kernel: negotiation bookkeeping",
    "withdraw": "outside kernel: negotiation bookkeeping",
    "advance_costs": "outside kernel: negotiation bookkeeping",
    "update_history": "outside kernel: negotiation bookkeeping",
    "count_congested_wires": "outside kernel: negotiation bookkeeping",
    "overused_wires": "outside kernel: negotiation bookkeeping",
    "uphill_search_to": "kernel: uphill_search_to (constant nets)",
    "compute_route_nroute": "outside kernel: compute_route_nroute rest",
    "route_nets_report": "outside kernel: route_nets_report rest",
}


def short_name(frame: str) -> str:
    previous = None
    while previous != frame:
        previous = frame
        frame = re.sub(r"<[^<>]*>", "", frame)
    return frame.rsplit("::", 1)[-1].strip()


def classify(stack: list[str]) -> str:
    names = [short_name(frame) for frame in stack]
    kernel = [i for i, name in enumerate(names) if name == "astar_search"]
    if kernel:
        below = names[kernel[-1] + 1 :]
        for name in below:
            if name in KERNEL_FRAMES:
                return KERNEL_FRAMES[name]
        if "{closure#2}" in below:
            return "kernel: expansion closure self"
        if any(name in WALK_FRAMES for name in below):
            return "graph: pips_downhill_cb walk"
        return "kernel: astar_search body"
    for name in reversed(names):
        if name in OUTSIDE_FRAMES:
            return OUTSIDE_FRAMES[name]
    return "outside routing (sampler, idle, other)"


def summary(frame: pl.DataFrame, column: str) -> str:
    values = frame[column].to_numpy()
    if values.size == 0:
        return f"{column}: empty"
    parts = [f"p{int(q * 100)}={np.quantile(values, q):.6g}" for q in QUANTILES]
    return (
        f"{column}: n={values.size} mean={values.mean():.6g} "
        + " ".join(parts)
        + f" max={values.max():.6g}"
    )


def folded_report(path: Path) -> None:
    totals: Counter[str] = Counter()
    for line in path.read_text().splitlines():
        stack_text, count = line.rsplit(" ", 1)
        totals[classify(stack_text.split(";")[1:])] += int(count)
    total = sum(totals.values())
    print(f"## time split, {total} samples")
    for label, count in totals.most_common():
        print(f"{label:45s} {count:9d} {100 * count / total:6.2f}%")


def iteration_report(out: Path, searches: pl.DataFrame) -> None:
    iteration_text = (out / "iterations.csv").read_text()
    spans = pl.read_csv(out / "spans.csv")
    print("## iterations")
    if iteration_text.startswith("error"):
        print(iteration_text.strip())
        iterations = spans.select("iteration")
    else:
        iterations = pl.read_csv(out / "iterations.csv")
    per_iteration = searches.group_by("iteration").agg(
        pl.len().alias("searches"),
        pl.col("net").n_unique().alias("nets_searched"),
        (pl.col("ns").sum() / 1e9).alias("search_cpu_s"),
        pl.col("pops").sum().alias("pops"),
    )
    table = iterations.join(spans.rename({"ns": "wall_ns"}), on="iteration").join(
        per_iteration, on="iteration", how="left"
    )
    table = table.with_columns((pl.col("wall_ns") / 1e9).alias("wall_s")).drop(
        "wall_ns"
    )
    with pl.Config(tbl_rows=-1, tbl_cols=-1, tbl_width_chars=250):
        print(table.sort("iteration"))
    print(
        f"total wall_s in passes {table['wall_s'].sum():.3f}, search cpu_s {table['search_cpu_s'].sum():.3f}"
    )


def per_search_report(searches: pl.DataFrame) -> None:
    print("## per search")
    for column in (
        "pops",
        "pushes",
        "expanded",
        "stale_pops",
        "path_pips",
        "manhattan",
        "sources",
        "ns",
        "reached_wires",
    ):
        if column == "reached_wires" and searches[column].max() < 0:
            continue
        print(summary(searches, column))
    print(searches.group_by("exit").len())
    later = searches.filter(pl.col("iteration") > 0)
    print("iteration >= 1 only:")
    for column in ("pops", "expanded", "path_pips", "manhattan", "ns"):
        print(" ", summary(later, column))
    print(
        summary(
            searches.group_by("iteration", "net").agg(
                pl.len().alias("sink_searches_per_net")
            ),
            "sink_searches_per_net",
        )
    )
    pops = searches.sort("pops", descending=True)["pops"].to_numpy()
    cumulative = np.cumsum(pops) / pops.sum()
    for share in (0.01, 0.1):
        top = int(len(pops) * share)
        print(
            f"top {share:.0%} of searches by pops hold {cumulative[top - 1]:.4f} of all pops"
        )


def repetition_report(searches: pl.DataFrame) -> None:
    print("## repetition across iterations")
    keyed = searches.select("iteration", "net", "sink", "source_digest", "path_digest")
    previous = keyed.with_columns(pl.col("iteration") + 1).rename(
        {"source_digest": "prev_source", "path_digest": "prev_path"}
    )
    joined = keyed.filter(pl.col("iteration") > 0).join(
        previous, on=["iteration", "net", "sink"], how="left"
    )
    same_sources = (joined["source_digest"] == joined["prev_source"]).fill_null(
        value=False
    )
    same_path = (joined["path_digest"] == joined["prev_path"]).fill_null(value=False)
    n = joined.height
    print(f"searches in iterations >= 1: {n}")
    if n == 0:
        return
    print(
        f"same (net, sink) searched previous iteration: {joined['prev_source'].is_not_null().sum() / n:.4f}"
    )
    print(
        f"identical source set and sink as previous iteration: {same_sources.sum() / n:.4f}"
    )
    print(
        f"identical sources and identical resulting path: {(same_sources & same_path).sum() / n:.4f}"
    )
    print(f"identical resulting path (any sources): {same_path.sum() / n:.4f}")
    first = keyed.group_by("net", "sink", "source_digest").agg(
        pl.col("iteration").min().alias("first")
    )
    repeat_any = keyed.join(first, on=["net", "sink", "source_digest"]).filter(
        pl.col("iteration") > pl.col("first")
    )
    print(
        f"identical (sources, sink) seen in any earlier iteration: {repeat_any.height / n:.4f}"
    )
    flags = joined.with_columns(
        same_sources.alias("same_sources"),
        (same_sources & same_path).alias("same_both"),
    )
    with pl.Config(tbl_rows=-1):
        print(
            flags.group_by("iteration")
            .agg(pl.col("same_sources").mean(), pl.col("same_both").mean())
            .sort("iteration")
        )


def lookahead_report(searches: pl.DataFrame) -> None:
    print("## lookahead quality, reached searches with positive cost")
    reached = searches.filter(
        (pl.col("exit") == "Reached") & (pl.col("reached_cost") > 0)
    ).with_columns(
        (
            pl.col("source_estimate")
            / (pl.col("reached_cost") + pl.col("reached_penalty"))
        ).alias("h_over_total"),
        (pl.col("source_estimate") / pl.col("reached_cost")).alias("h_over_delay"),
        (
            pl.col("reached_penalty")
            / (pl.col("reached_cost") + pl.col("reached_penalty"))
        ).alias("penalty_share"),
        (pl.col("expanded") / pl.col("path_pips").clip(lower_bound=1)).alias(
            "expanded_per_path_pip"
        ),
    )
    for column in (
        "h_over_total",
        "h_over_delay",
        "penalty_share",
        "expanded_per_path_pip",
    ):
        print(summary(reached, column))
    per_pip = reached.with_columns(
        (
            (pl.col("reached_cost") + pl.col("reached_penalty"))
            / pl.col("path_pips").clip(lower_bound=1)
        ).alias("true_cost_per_pip")
    )
    print(summary(per_pip, "true_cost_per_pip"))
    buckets = searches.with_columns(
        pl.col("manhattan").clip(upper_bound=5).alias("manhattan_bucket")
    )
    shares = buckets.group_by("manhattan_bucket").agg(
        (pl.len() / searches.height).alias("search_share"),
        (pl.col("pops").sum() / searches["pops"].sum()).alias("pop_share"),
        pl.col("pops").median().alias("median_pops"),
    )
    with pl.Config(tbl_rows=-1):
        print(shares.sort("manhattan_bucket"))
    far = reached.filter(pl.col("manhattan") >= 5)
    print("manhattan >= 5:")
    for column in ("h_over_total", "h_over_delay", "expanded_per_path_pip"):
        print(" ", summary(far, column))


def cost_report(out: Path) -> None:
    path = out / "cost_diffs.csv"
    if not path.exists() or pl.read_csv(path).height == 0:
        return
    print("## wire cost changes between consecutive iterations")
    diffs = pl.read_csv(path).with_columns(
        (pl.col("changed") / pl.col("tracked_wires")).alias("changed_frac_tracked"),
        (pl.col("changed_and_reached") / pl.col("reached_previous_iteration")).alias(
            "changed_frac_reached"
        ),
    )
    with pl.Config(tbl_rows=-1, tbl_cols=-1, tbl_width_chars=250):
        print(diffs)


def parallel_report(out: Path, searches: pl.DataFrame) -> None:
    print("## net-level parallelism, device split at the centre of all net boxes")
    boxes = pl.read_csv(out / "net_bbox.csv")
    mid_x = (boxes["x0"].min() + boxes["x1"].max()) / 2
    mid_y = (boxes["y0"].min() + boxes["y1"].max()) / 2
    boxes = boxes.with_columns(
        ((pl.col("x1") < mid_x) | (pl.col("x0") > mid_x)).alias("in_half_x"),
        ((pl.col("y1") < mid_y) | (pl.col("y0") > mid_y)).alias("in_half_y"),
    ).with_columns((pl.col("in_half_x") & pl.col("in_half_y")).alias("in_quadrant"))
    later = searches.filter(pl.col("iteration") > 0)
    net_time = later.group_by("net").agg(pl.col("ns").sum())
    joined = boxes.join(net_time, on="net", how="left").fill_null(0)
    total_ns = max(joined["ns"].sum(), 1)
    for column in ("in_half_x", "in_quadrant"):
        mask = joined[column]
        print(
            f"{column}: nets {mask.mean():.4f}, search time share (iterations >= 1) {joined.filter(mask)['ns'].sum() / total_ns:.4f}"
        )
    per_net = later.group_by("iteration", "net").agg(pl.col("ns").sum())
    print(summary(per_net, "ns"))
    largest = per_net.group_by("iteration").agg(
        (pl.col("ns").max() / pl.col("ns").sum()).alias("largest_net_share")
    )
    print(summary(largest, "largest_net_share"))


def main() -> None:
    out = Path(sys.argv[1])
    searches = pl.read_csv(out / "searches.csv")
    iteration_report(out, searches)
    per_search_report(searches)
    repetition_report(searches)
    lookahead_report(searches)
    cost_report(out)
    parallel_report(out, searches)
    folded = out / "folded.txt"
    if folded.exists():
        folded_report(folded)


if __name__ == "__main__":
    main()
