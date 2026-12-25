"""Import a raw ISPD 2016 design and keep its IBUF, OBUF and BUFGCE cells and LUT arities.

Unlike `run_ispd_benchmarks`, cells keep their types so the `.pl` FIXED positions
can anchor I/O and clock cells; meta.json carries them as `fixed_placements`.
Pin names map to the xc_ultrascale chipdb (LUT I0.. -> I[0].., O -> F; FDRE C -> CLK, R/CE dropped).
"""

from collections import Counter
from pathlib import Path  # noqa: TC003 - typer reads the annotation at run time
from typing import Annotated

import typer
from bookshelf import (
    Json,
    Pin,
    connect,
    parse_fixed,
    parse_lib,
    parse_nets,
    parse_nodes,
    write_json,
    yosys_cell,
    yosys_design,
)

FLIP_FLOPS = {"FDRE", "FDSE", "FDCE", "FDPE"}
FLIP_FLOP_PORTS = {"D": "D", "C": "CLK", "CK": "CLK", "CLK": "CLK", "Q": "Q"}


def cell_ports(master: str, pins: list[Pin]) -> dict[str, str]:
    """Chipdb cell port of each master pin. Pins without a port are absent."""
    if master in FLIP_FLOPS:
        ports = {pin.name: FLIP_FLOP_PORTS.get(pin.name.upper()) for pin in pins}
        return {pin: port for pin, port in ports.items() if port}
    if master.startswith("LUT"):
        inputs = [pin.name for pin in pins if pin.direction == "input"]
        outputs = [pin.name for pin in pins if pin.direction == "output"]
        ports = {pin: f"I[{index}]" for index, pin in enumerate(inputs)}
        return ports | dict.fromkeys(outputs, "F")
    return {pin.name: pin.name for pin in pins}


def make_cell(
    node: str, master: str, pins: list[Pin], bits: dict[str, int]
) -> Json | str:
    """The Yosys cell, or the reason why the design cannot use this node."""
    ports = cell_ports(master, pins)
    wired = [pin for pin in pins if pin.name in ports and pin.name in bits]
    directions = {ports[pin.name]: pin.direction for pin in wired}
    connections = {ports[pin.name]: [bits[pin.name]] for pin in wired}
    if master.startswith("LUT"):
        inputs = [f"I[{index}]" for index in range(int(master.removeprefix("LUT")))]
        connections = {port: ["0"] for port in inputs} | connections
        directions = dict.fromkeys(inputs, "input") | directions
        if "F" not in connections:
            return "no-output"
    if not connections:
        return "no-connections"
    return yosys_cell(
        "FDRE" if master in FLIP_FLOPS | {"FDR", "FDS", "FDC", "FDP"} else master,
        node=node,
        master=master,
        directions=directions,
        connections=connections,
    )


def main(
    design_dir: Path,
    output_json: Path,
    *,
    per_port_tieoff: Annotated[  # noqa: ARG001 - accepted, but not implemented
        bool,
        typer.Option(
            "--per-port-tieoff",
            help="Split shared GND/VCC nets into per-cell-port tieoffs (TODO)",
        ),
    ] = False,
) -> None:
    """Write DESIGN_DIR as Yosys JSON to OUTPUT_JSON, with a .meta.json next to it."""
    nodes = parse_nodes(design_dir / "design.nodes")
    nets = parse_nets(design_dir / "design.nets")
    fixed = parse_fixed(design_dir / "design.pl")
    lib = parse_lib(design_dir / "design.lib")
    print(
        f"Parsed: {len(nodes)} nodes, {len(nets)} nets, {len(fixed)} fixed, {len(lib)} masters"
    )
    type_counts = Counter(node.master for node in nodes)
    for master, count in type_counts.most_common():
        print(f"  {master:>10}: {count}")

    masters = {name.upper(): master.pins for name, master in lib.items()}
    connected = connect(nets)
    cells: Json = {}
    fixed_placements: list[Json] = []
    skipped: Counter[str] = Counter()
    for node in nodes:
        master = node.master.upper()
        if master not in masters:
            skipped[f"{master}:no-master"] += 1
            continue
        bits = connected.node_bits.get(node.name, {})
        cell = make_cell(node.name, master, masters[master], bits)
        if isinstance(cell, str):
            skipped[f"{master}:{cell}"] += 1
            continue
        cells[node.name] = cell
        if node.name in fixed:
            x, y, z = fixed[node.name]
            fixed_placements.append(
                {"cell": node.name, "x": x, "y": y, "z": z, "cell_type": cell["type"]}
            )

    print(f"Emitted: {len(cells)} cells, {len(fixed_placements)} fixed placements")
    if skipped:
        print("Skipped:")
        for reason, count in sorted(skipped.items()):
            print(f"  {reason}: {count}")

    write_json(
        output_json,
        yosys_design(
            "eisenjoch.import_ispd_raw",
            ports={},
            cells=cells,
            netnames=connected.netnames,
        ),
    )
    write_json(
        output_json.with_suffix(".meta.json"),
        {
            "name": design_dir.name,
            "cell_counts": type_counts,
            "fixed_placements": fixed_placements,
            "skipped_masters": skipped,
        },
    )


if __name__ == "__main__":
    typer.run(main)
