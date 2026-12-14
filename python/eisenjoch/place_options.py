from dataclasses import dataclass
from enum import StrEnum


class Placer(StrEnum):
    HEAP = "heap"
    SA = "sa"
    OPT_TRANS = "opt_trans"
    LAND_USE = "land_use"
    ELECTRO = "electro"


class Router(StrEnum):
    ROUTER1 = "router1"
    NROUTE = "nroute"
    RASTER = "raster"
    CORRIDOR = "corridor"
    NATIVE_ROUTER2 = "native-router2"


class InitStrategy(StrEnum):
    """Where opt_trans puts each cell before its first iteration."""

    RANDOM_BEL = "random_bel"
    CENTROID = "centroid"
    UNIFORM = "uniform"
    TOPOLOGICAL = "topological"


class TimingCriticality(StrEnum):
    """Where land_use takes net criticalities from when `timing_weight` is positive."""

    IDEAL = "ideal"
    ZONE_PLACED = "zone_placed"


@dataclass(frozen=True, kw_only=True)
class PlaceOptions:
    """Placer choice and tuning that `Context.place` reads by attribute name.

    `congestion_weight` applies to heap and sa, `max_iters` to opt_trans and electro,
    `init_strategy` to opt_trans and `timing_criticality` to land_use.
    """

    placer: Placer = Placer.HEAP
    seed: int = 1
    max_iters: int | None = None
    congestion_weight: float = 1.0
    timing_weight: float = 0.0
    init_strategy: InitStrategy = InitStrategy.TOPOLOGICAL
    num_threads: int = 8
    legalization: str = "pin_access"
    timing_criticality: TimingCriticality = TimingCriticality.IDEAL
