from collections.abc import Iterable, Sequence
from pathlib import Path
from typing import TypedDict, final

from .chipdb import DeviceSection, FasmNames, Feature
from .place_options import PlaceOptions

PLACERS: list[str]
ROUTERS: list[str]
INIT_STRATEGIES: list[str]

type SettingValue = str | list[tuple[str, list[str]]]

def add_device_section(chip_data: bytes, *, section: DeviceSection) -> bytes: ...
def add_fabulous_device_section(chip_data: bytes) -> bytes: ...
def read_chip_data(
    chip_data: bytes, *, chip_words: int, bel_words: int, pip_words: int
) -> ChipData: ...
def add_fasm_names(chip_data: bytes, *, names: FasmNames) -> bytes: ...
def add_fasm_names_file(chip_data: bytes, *, file: str) -> bytes: ...
def measure_costs(*, circt: Path, technology: Path, chipdb: Path) -> str: ...
def synthesise(
    sources: Sequence[Path],
    *,
    top: str,
    circt: Path,
    technology: Path,
    chipdb: Path,
    costs: Path,
    output: Path,
    passes: str | None = None,
    library_cells: bool = False,
) -> str: ...

WORD_LEVEL_PASSES: str

@final
class ChipData:
    @property
    def uarch(self) -> str: ...
    @property
    def extra(self) -> list[int]: ...
    @property
    def tile_types(self) -> list[ChipTileType]: ...

@final
class ChipTileType:
    @property
    def name(self) -> str: ...
    @property
    def bels(self) -> list[ChipBel]: ...
    @property
    def wires(self) -> list[ChipWire]: ...
    @property
    def pips(self) -> list[ChipPip]: ...

@final
class ChipBel:
    @property
    def name(self) -> str: ...
    @property
    def bel_type(self) -> str: ...
    @property
    def z(self) -> int: ...
    @property
    def site(self) -> int: ...
    @property
    def extra(self) -> list[int]: ...
    @property
    def pins(self) -> list[ChipBelPin]: ...

@final
class ChipBelPin:
    @property
    def name(self) -> str: ...
    @property
    def wire(self) -> int: ...
    @property
    def is_output(self) -> bool: ...

@final
class ChipWire:
    @property
    def name(self) -> str: ...
    @property
    def wire_type(self) -> str: ...
    @property
    def flags(self) -> int: ...

@final
class ChipPip:
    @property
    def source(self) -> int: ...
    @property
    def destination(self) -> int: ...
    @property
    def flags(self) -> int: ...
    @property
    def extra(self) -> list[int]: ...

def site_settings(
    prefix: str, features: Iterable[Feature]
) -> list[tuple[str, SettingValue]]: ...

class PlacementDensity(TypedDict):
    max_density: float
    avg_density: float
    hotspot: tuple[int, int]
    hot_regions: int
    grid: list[tuple[int, int, float]]

class CongestionEstimate(TypedDict):
    max_congestion: float
    avg_congestion: float
    hotspot: tuple[int, int]
    hotspot_axis: str
    hot_edges: list[tuple[int, int, str, float]]

@final
class TimingReport:
    fmax_mhz: float | None
    wns_ns: float | None
    tns_ns: float
    num_failing: int
    num_endpoints: int
    hold_wns_ns: float | None
    hold_tns_ns: float
    num_hold_failing: int
    num_hold_endpoints: int
    num_unclocked: int
    num_no_launch: int
    num_no_capture: int
    nextpnr_json: str

@final
class UtilizationReport:
    rows: list[tuple[str, int, int, float]]
    total_cells: int
    total_nets: int
    placed_cells: int
    text: str

@final
class IopathDelay:
    from_port: str
    to_port: str
    launch_edge: str | None
    early_ps: int
    late_ps: int

@final
class TimingCheck:
    data_port: str
    clock_port: str
    clock_edge: str
    setup_ps: int
    hold_ps: int

@final
class CellDelays:
    instance: str
    cell_type: str
    iopaths: list[IopathDelay]
    checks: list[TimingCheck]

@final
class InterconnectDelay:
    source_instance: str
    source_port: str
    load_instance: str
    load_port: str
    early_ps: int
    late_ps: int

@final
class BackAnnotation:
    design: str
    cells: list[CellDelays]
    interconnects: list[InterconnectDelay]

@final
class FasmFeature:
    tile: str
    feature: str
    bits: list[bool] | None

@final
class Context:
    def __new__(
        cls,
        *,
        chipdb: str | None = None,
        device: str | None = None,
        constids: str | None = None,
        package: str | None = None,
    ) -> Context: ...
    @property
    def width(self) -> int: ...
    @property
    def height(self) -> int: ...
    @property
    def cells(self) -> list[str]: ...
    @property
    def nets(self) -> list[str]: ...
    def load_design(self, path: str) -> None: ...
    def add_cell_type_alias(self, cell_type: str, bel_type: str) -> None: ...
    def add_region(self, name: str, rects: Sequence[Sequence[int]]) -> int: ...
    def constrain_cell_to_region(self, cell: str, region: int) -> None: ...
    def constrain_cells_to_region(self, cells: Sequence[str], region: int) -> None: ...
    def save_checkpoint(self, path: str) -> None: ...
    def load_checkpoint(self, path: str) -> None: ...
    def pack(self, *, plugin: str | None = None, min_ii: int | None = None) -> None: ...
    def place_cell(self, cell: str, x: int, y: int, bel_name: str) -> None: ...
    def place(self, options: PlaceOptions) -> None: ...
    def refine(
        self,
        *,
        timing_driven: bool,
        crit_norm: str,
        delay_model: str,
        tail_gain: float | None = None,
    ) -> None: ...
    def phys_opt(self) -> str: ...
    def route(
        self,
        *,
        router: str = "nroute",
        bb_margin: int | None = None,
        max_iterations: int | None = None,
        skip_unplaced: bool = False,
        timing_driven: bool = False,
        native_binary: str | None = None,
        seed: int = 1,
    ) -> None: ...
    def refine_routed_timing(self, passes: int) -> list[int]: ...
    def add_clock(self, net_name: str, *, freq_mhz: float) -> None: ...
    def constrain_clocks(self, *, freq_mhz: float) -> list[str]: ...
    def apply_pcf(self, *, pcf: str) -> list[str]: ...
    def set_clock_skew(self, *, table: str) -> None: ...
    def apply_sdc(self, *, sdc: str) -> None: ...
    def timing_report(
        self, *, stage: str, paths_per_domain: int = 1
    ) -> TimingReport: ...
    def routed_back_annotation(self) -> BackAnnotation: ...
    def require_fasm_names(self) -> None: ...
    def fasm_features(self) -> list[FasmFeature]: ...
    def fasm_text(self) -> str: ...
    def annotated_fasm_text(self, part: str | None = None) -> str: ...
    def fasm_part(self, part: str | None = None) -> str: ...
    def tie_off(self, net: str, *, wires: Sequence[str]) -> str: ...
    def configure_unused_bel(self, bel: str, *, features: Sequence[str]) -> bool: ...
    @staticmethod
    def reopen(chipdb: Path, netlist: Path) -> Context: ...
    def routed_json(self) -> str: ...
    def routed_mlir(self) -> str: ...
    def utilization_report(self) -> UtilizationReport: ...
    def placement_density(self, window: int = 10) -> PlacementDensity: ...
    def congestion_estimate(self, threshold: float = 0.5) -> CongestionEstimate: ...
    def total_hpwl(self) -> float: ...
    def total_hpwl_locked_only(self) -> float: ...
    def total_line_estimate(self) -> float: ...
    def total_routed_wirelength(self) -> int: ...
    def total_congestion_cost(self) -> float: ...
