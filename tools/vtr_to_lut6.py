import json
import sys
from pathlib import Path

LUT_INPUTS = 6
ZERO_INIT = "0" * 64


def lut6(inputs: list, output: int) -> dict:
    assert len(inputs) <= LUT_INPUTS, f"{len(inputs)} inputs exceed a LUT6"
    padded = inputs + ["0"] * (LUT_INPUTS - len(inputs))
    connections = {f"I[{i}]": [bit] for i, bit in enumerate(padded)}
    connections["F"] = [output]
    directions = {f"I[{i}]": "input" for i in range(LUT_INPUTS)} | {"F": "output"}
    return {
        "type": "LUT6",
        "parameters": {"INIT": ZERO_INIT},
        "port_directions": directions,
        "connections": connections,
        "attributes": {},
        "hide_name": 1,
    }


def dff(clock: int, data: int, output: int) -> dict:
    return {
        "type": "DFF",
        "parameters": {},
        "port_directions": {"CLK": "input", "D": "input", "Q": "output"},
        "connections": {"CLK": [clock], "D": [data], "Q": [output]},
        "attributes": {},
        "hide_name": 1,
    }


def convert(module: dict) -> dict:
    next_bit = 1 + max(
        bit
        for cell in module["cells"].values()
        for bits in cell["connections"].values()
        for bit in bits
        if isinstance(bit, int)
    )
    cells: dict[str, dict] = {}
    for name, cell in module["cells"].items():
        kind = cell["type"]
        conn = cell["connections"]
        if kind == "$scopeinfo":
            continue
        if kind == "$lut":
            cells[name] = lut6(conn["A"], conn["Y"][0])
            continue
        assert kind.startswith(("$_DFF", "$_SDFF", "$_DLATCH")), (
            f"unmapped cell type {kind}"
        )
        clock_port = "E" if kind.startswith("$_DLATCH") else "C"
        controls = [
            conn[port][0] for port in ("E", "R") if port in conn and port != clock_port
        ]
        data = conn["D"][0]
        if controls:
            cells[f"{name}$next"] = lut6([data, *controls, conn["Q"][0]], next_bit)
            data = next_bit
            next_bit += 1
        cells[name] = dff(conn[clock_port][0], data, conn["Q"][0])
    return {"attributes": {"top": "1"}, "ports": {}, "cells": cells, "netnames": {}}


def main() -> None:
    source, target = Path(sys.argv[1]), Path(sys.argv[2])
    design = json.loads(source.read_text())
    ((name, module),) = design["modules"].items()
    target.write_text(
        json.dumps({"creator": "vtr_to_lut6", "modules": {name: convert(module)}})
    )


if __name__ == "__main__":
    main()
