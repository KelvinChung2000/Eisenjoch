from dataclasses import dataclass
from enum import StrEnum


class TimingCriticality(StrEnum):
    """Where land_use takes net criticalities from when `timing_weight` is positive."""

    IDEAL = "ideal"
    ZONE_PLACED = "zone_placed"


@dataclass(frozen=True, kw_only=True)
class PlaceOptions:
    """Placer choice and tuning that `Context.place` reads by attribute name.

    `placer` is heap, sa, opt_trans (alias hydraulic), land_use or electro. `congestion_weight`
    applies to heap and sa, `max_iters` to opt_trans and electro, `timing_criticality` to land_use.
    """

    placer: str = "heap"
    seed: int = 1
    max_iters: int | None = None
    congestion_weight: float = 1.0
    timing_weight: float = 0.0
    init_strategy: str = "topological"
    num_threads: int = 8
    legalization: str = "pin_access"
    timing_criticality: TimingCriticality = TimingCriticality.IDEAL
