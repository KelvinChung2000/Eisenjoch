from importlib.util import find_spec

from .place_options import InitStrategy as InitStrategy
from .place_options import PlaceOptions as PlaceOptions
from .place_options import Placer as Placer
from .place_options import Router as Router
from .place_options import TimingCriticality as TimingCriticality

HAS_EXTENSION = find_spec(f"{__name__}.eisenjoch") is not None
"""Whether the Rust extension is built. The pure-Python modules work without it."""

if HAS_EXTENSION:
    from .eisenjoch import INIT_STRATEGIES as INIT_STRATEGIES
    from .eisenjoch import PLACERS as PLACERS
    from .eisenjoch import ROUTERS as ROUTERS
    from .eisenjoch import WORD_LEVEL_PASSES as WORD_LEVEL_PASSES
    from .eisenjoch import BackAnnotation as BackAnnotation
    from .eisenjoch import CellDelays as CellDelays
    from .eisenjoch import Context as Context
    from .eisenjoch import FasmFeature as FasmFeature
    from .eisenjoch import InterconnectDelay as InterconnectDelay
    from .eisenjoch import IopathDelay as IopathDelay
    from .eisenjoch import TimingCheck as TimingCheck
    from .eisenjoch import TimingReport as TimingReport
    from .eisenjoch import UtilizationReport as UtilizationReport
    from .eisenjoch import add_fasm_names as add_fasm_names
    from .eisenjoch import add_fasm_names_file as add_fasm_names_file
    from .eisenjoch import measure_costs as measure_costs
    from .eisenjoch import site_settings as site_settings
    from .eisenjoch import synthesise as synthesise
