"""Convert ISPD FPGA placement benchmarks into Yosys JSON and run them on the synthetic chipdb.

Approximate only: contest device geometry, BEL numbering and 2017 clock legalization
are not modelled, so fixed IOs stay fixed but not at their contest coordinates.
"""

import json
import sys
import time
from collections import Counter
from enum import Enum, auto
from pathlib import Path  # noqa: TC003 - typer reads the annotation at run time
from typing import TYPE_CHECKING, Annotated, Literal

import typer
from bookshelf import (
    Json,
    Master,
    connect,
    parse_fixed,
    parse_lib,
    parse_nets,
    parse_nodes,
    write_json,
    yosys_cell,
    yosys_design,
)
from eisenjoch import Context, PlaceOptions, Placer
from io_placement import (
    CLOCK_PADS,
    IO_CELL_PREFIX,
    is_clock,
    lock_to_clock_pads,
    lock_to_perimeter,
)
from ispd_benchmarks import DEFAULT_ROOT, Year, inspect_benchmark
from run_benchmarks import Grid, bb_margin, fitting_grid, get_or_create_chipdb

if TYPE_CHECKING:
    from ispd_benchmarks import Manifest

CONVERTED_FILES = ("lib", "nets", "nodes", "pl")
CLOCK_BUFFERS = {"BUFGCE", "BUFG", "BUFGCTRL"}


class Kind(Enum):
    TERMINAL = auto()
    LUT = auto()
    LATCH = auto()
    FLIP_FLOP = auto()
    UNSUPPORTED = auto()


def classify(master: Master, *, is_terminal: bool) -> Kind:
    name = master.name.upper()
    outputs = master.pins_of("output")
    clocks = [pin for pin in master.pins if pin.is_clock]
    if is_terminal or name in {"IBUF", "OBUF"} | CLOCK_BUFFERS:
        return Kind.TERMINAL
    if "LUT" in name:
        return Kind.LUT
    if "LATCH" in name or name.startswith("LD"):
        return Kind.LATCH
    if "FF" in name or name.startswith("FD"):
        return Kind.FLIP_FLOP
    if clocks:
        has_q = any(pin.name.upper() == "Q" for pin in outputs)
        return Kind.FLIP_FLOP if has_q else Kind.UNSUPPORTED
    return (
        Kind.LUT if outputs and len(master.pins_of("input")) <= 6 else Kind.UNSUPPORTED
    )


def make_port(master: Master, bits: dict[str, int]) -> Json | None:
    """A terminal that drives a net is an input of the design. None when no pin has a net."""
    sides = [("output", "input"), ("input", "output")]
    if master.name.upper() == "OBUF":
        sides.reverse()
    for pin_direction, port_direction in sides:
        for pin in master.pins_of(pin_direction):
            if pin.name in bits:
                return {"direction": port_direction, "bits": [bits[pin.name]]}
    return None


def make_lut(node: str, master: Master, bits: dict[str, int]) -> Json | None:
    outputs = master.pins_of("output")
    if not outputs or outputs[0].name not in bits:
        return None
    inputs = [bits[pin.name] for pin in master.pins_of("input") if pin.name in bits]
    padded = (inputs + ["0"] * 6)[:6]
    connections = {f"I[{index}]": [bit] for index, bit in enumerate(padded)}
    return yosys_cell(
        "LUT6",
        node=node,
        master=master.name,
        directions=dict.fromkeys(connections, "input") | {"F": "output"},
        connections=connections | {"F": [bits[outputs[0].name]]},
        parameters={"INIT": "0" * 64},
    )


def make_register(
    node: str, master: Master, bits: dict[str, int], *, cell_type: str, clock: str
) -> Json | None:
    q = [pin for pin in master.pins_of("output") if pin.name.upper() == "Q"]
    d = [pin for pin in master.pins_of("input") if pin.name.upper() in {"D", "I"}]
    clk = [pin for pin in master.pins if pin.is_clock]
    if not all(pins and pins[0].name in bits for pins in (q, d, clk)):
        return None
    return yosys_cell(
        cell_type,
        node=node,
        master=master.name,
        directions={"D": "input", clock: "input", "Q": "output"},
        connections={
            "D": [bits[d[0].name]],
            clock: [bits[clk[0].name]],
            "Q": [bits[q[0].name]],
        },
    )


def make_cell(
    kind: Kind, node: str, master: Master, bits: dict[str, int]
) -> Json | None:
    match kind:
        case Kind.LUT:
            return make_lut(node, master, bits)
        case Kind.FLIP_FLOP:
            return make_register(node, master, bits, cell_type="DFF", clock="CLK")
        case Kind.LATCH:
            return make_register(node, master, bits, cell_type="DLATCH", clock="G")
        case _:
            return None


def convert_to_yosys(manifest: Manifest, ispd_root: Path) -> tuple[Json, Json]:
    """The design and its metadata. `manifest` must name every file of CONVERTED_FILES."""
    lib, nets, nodes, pl = (
        ispd_root / str(manifest.files[kind]) for kind in CONVERTED_FILES
    )
    masters = parse_lib(lib)
    connected = connect(parse_nets(nets))
    fixed = parse_fixed(pl)
    cells: Json = {}
    ports: Json = {}
    unsupported: set[str] = set()

    for node in parse_nodes(nodes):
        master = masters.get(node.master)
        bits = connected.node_bits.get(node.name, {})
        kind = (
            classify(master, is_terminal=node.is_terminal)
            if master
            else Kind.UNSUPPORTED
        )
        if master and kind is Kind.TERMINAL and (port := make_port(master, bits)):
            ports[node.name] = port
        elif master and (cell := make_cell(kind, node.name, master, bits)):
            cells[node.name] = cell
        else:
            unsupported.add(node.master)

    design = yosys_design(
        "eisenjoch.ispd_converter",
        ports=ports,
        cells=cells,
        netnames=connected.netnames,
    )
    meta = {
        "year": manifest.year,
        "name": manifest.name,
        "generated_json": f"{manifest.name}.json",
        "generated_at": int(time.time()),
        "fixed_port_names": sorted(ports.keys() & fixed.keys()),
        "unsupported_masters": sorted(unsupported),
        "cell_counts": Counter(cell["type"] for cell in cells.values()),
        "port_count": len(ports),
    }
    return design, meta


def pick_grid(meta: Json) -> Grid:
    counts = meta["cell_counts"]
    registers = counts.get("DFF", 0) + counts.get("DLATCH", 0)
    return fitting_grid(max(counts.get("LUT6", 0), registers), ios=meta["port_count"])


def lock_fixed_ios(ctx: Context, port_names: list[str]) -> None:
    """The placer places the clock IOs that find no clock pad."""
    known = set(ctx.cells)
    cells = [f"{IO_CELL_PREFIX}{name}" for name in port_names]
    clocks = [cell for cell in cells if cell in known and is_clock(cell)]
    others = [cell for cell in cells if cell in known and not is_clock(cell)]
    lock_to_clock_pads(ctx, clocks)
    lock_to_perimeter(ctx, others, reserved=CLOCK_PADS[: len(clocks)])


def run_flow(
    json_path: Path, chipdb: Path, *, fixed_ports: list[str], placer: str, router: str
) -> None:
    ctx = Context(chipdb=str(chipdb))
    ctx.load_design(str(json_path))
    ctx.pack()
    lock_fixed_ios(ctx, fixed_ports)
    ctx.place(PlaceOptions(placer=Placer(placer), seed=42))
    ctx.route(router=router, bb_margin=bb_margin(ctx))
    timing = ctx.timing_report(stage="routed")
    report = {
        "cells": len(ctx.cells),
        "nets": len(ctx.nets),
        "fmax_mhz": timing.fmax_mhz,
        "wns_ns": timing.wns_ns,
        "tns_ns": timing.tns_ns,
        "num_failing": timing.num_failing,
        "num_endpoints": timing.num_endpoints,
    }
    print(json.dumps(report, indent=2, sort_keys=True))


def main(
    *,
    year: Annotated[Year, typer.Option()],
    benchmark: Annotated[str, typer.Option(help="Benchmark name")],
    ispd_root: Annotated[Path, typer.Option(help="ISPD dataset root")] = DEFAULT_ROOT,
    output_root: Annotated[
        Path, typer.Option(help="Generated output root")
    ] = DEFAULT_ROOT / "generated",
    placer: Annotated[
        Literal["heap", "sa", "opt_trans", "electro"], typer.Option()
    ] = "heap",
    router: Annotated[Literal["nroute", "raster"], typer.Option()] = "nroute",
    size: Annotated[
        Grid | None,
        typer.Option(
            parser=Grid.parse,
            metavar="WxH",
            help="Synthetic chipdb grid size, such as 50x40",
        ),
    ] = None,
    convert_only: Annotated[
        bool, typer.Option("--convert-only", help="Only emit JSON conversion output")
    ] = False,
) -> None:
    """Run approximate ISPD benchmarks."""
    root = ispd_root.resolve()
    manifest = inspect_benchmark(root, year, benchmark)
    missing = [kind for kind in CONVERTED_FILES if not manifest.files[kind]]
    if missing:
        sys.exit(
            f"benchmark is missing conversion-critical files: {', '.join(missing)}"
        )

    out_dir = output_root.resolve() / year / benchmark
    json_path = out_dir / f"{benchmark}.json"
    design, meta = convert_to_yosys(manifest, root)
    write_json(json_path, design)
    write_json(out_dir / f"{benchmark}.meta.json", meta)
    if convert_only:
        return

    if meta["unsupported_masters"]:
        sys.exit(
            f"unsupported masters prevent run: {', '.join(meta['unsupported_masters'])}"
        )
    run_flow(
        json_path,
        get_or_create_chipdb(size or pick_grid(meta), out_dir),
        fixed_ports=meta["fixed_port_names"],
        placer=placer,
        router=router,
    )


if __name__ == "__main__":
    typer.run(main)
