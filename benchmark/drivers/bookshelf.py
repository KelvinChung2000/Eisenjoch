"""Reads the Bookshelf files of the ISPD contests and writes the netlist as Yosys JSON."""

import json
from dataclasses import dataclass, field
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from collections.abc import Iterable, Iterator
    from pathlib import Path

type Json = dict[str, Any]

HEADERS = ("UCLA", "Num", "version")
CLOCK_PINS = {"CLK", "CK", "C", "G"}


@dataclass(kw_only=True)
class Pin:
    name: str
    direction: str = "input"
    is_clock: bool = False

    def apply(self, tokens: list[str]) -> None:
        """Take the direction and the clock mark from one line of the pin's entry."""
        for direction in ("INPUT", "INOUT", "OUTPUT"):
            if self.direction == "input" and direction in tokens:
                self.direction = direction.lower()
                break
        self.is_clock |= "CLOCK" in tokens


@dataclass(frozen=True, kw_only=True)
class Master:
    name: str
    pins: list[Pin] = field(default_factory=list)

    def pins_of(self, direction: str) -> list[Pin]:
        return [pin for pin in self.pins if pin.direction == direction]


@dataclass(frozen=True, kw_only=True)
class Node:
    name: str
    master: str
    is_terminal: bool


@dataclass(frozen=True, kw_only=True)
class Net:
    name: str
    pins: list[tuple[str, str]] = field(default_factory=list)


def data_lines(path: Path, *, skip: tuple[str, ...] = ()) -> Iterator[str]:
    """Stripped lines without the blank ones, the comments and those that start with *skip*."""
    for raw_line in path.read_text().splitlines():
        line = raw_line.strip()
        if line and not line.startswith(("#", *skip)):
            yield line


def parse_lib(path: Path) -> dict[str, Master]:
    masters: dict[str, Master] = {}
    master: Master | None = None
    for line in data_lines(path):
        tokens = line.replace(":", " ").split() or [""]
        keywords = [token.upper() for token in tokens]
        match keywords[0], len(tokens) > 1:
            case ("CELL" | "MACRO", True):
                master = masters[tokens[1]] = Master(name=tokens[1])
            case (head, _) if head.startswith("END"):
                master = None
            case ("PIN", True) if master:
                is_clock = keywords[1] in CLOCK_PINS
                master.pins.append(Pin(name=tokens[1], is_clock=is_clock))
                master.pins[-1].apply(keywords)
            case _ if master and master.pins:
                master.pins[-1].apply(keywords)
    return masters


def parse_nodes(path: Path) -> list[Node]:
    lines = (line.split() for line in data_lines(path, skip=HEADERS))
    return [
        Node(
            name=name,
            master=master,
            is_terminal=any(token.lower() == "terminal" for token in rest),
        )
        for name, master, *rest in (parts for parts in lines if len(parts) > 1)
    ]


def parse_nets(path: Path) -> list[Net]:
    """Accept the `net <name> <degree>` header of 2016 and `NetDegree : <degree> <name>`."""
    nets: list[Net] = []
    remaining = 0
    for line in data_lines(path, skip=HEADERS):
        parts = line.split()
        if line.startswith("NetDegree"):
            nets.append(Net(name=parts[-1]))
            remaining = int(parts[2] if parts[1] == ":" else parts[1])
        elif parts[0] == "net" and len(parts) > 2:
            nets.append(Net(name=parts[1]))
            remaining = int(parts[2])
        elif remaining > 0 and len(parts) > 1:
            nets[-1].pins.append((parts[0], parts[1]))
            remaining -= 1
    return nets


def parse_fixed(path: Path) -> dict[str, tuple[int, int, int]]:
    """The x, y and z of each node that the placement file marks as FIXED."""
    return {
        name: (int(x), int(y), int(z))
        for name, x, y, z, *marks in (
            parts for parts in map(str.split, data_lines(path)) if len(parts) > 3
        )
        if "FIXED" in "".join(marks).upper()
    }


@dataclass(frozen=True)
class Connections:
    """Yosys bit numbers of the nets, which start at 2 because 0 and 1 are constants."""

    netnames: Json
    node_bits: dict[str, dict[str, int]]


def connect(nets: Iterable[Net]) -> Connections:
    netnames: Json = {}
    node_bits: dict[str, dict[str, int]] = {}
    for net in nets:
        entry = {"hide_name": 0, "bits": [len(netnames) + 2], "attributes": {}}
        [bit] = netnames.setdefault(net.name, entry)["bits"]
        for node, pin in net.pins:
            node_bits.setdefault(node, {})[pin] = bit
    return Connections(netnames, node_bits)


def yosys_cell(
    cell_type: str,
    *,
    node: str,
    master: str,
    directions: dict[str, str],
    connections: Json,
    parameters: Json | None = None,
) -> Json:
    return {
        "hide_name": 0,
        "type": cell_type,
        "parameters": parameters or {},
        "attributes": {"src_master": master, "src_instance": node},
        "port_directions": directions,
        "connections": connections,
    }


def yosys_design(creator: str, *, ports: Json, cells: Json, netnames: Json) -> Json:
    top = {
        "attributes": {"top": "1"},
        "ports": ports,
        "cells": cells,
        "netnames": netnames,
    }
    return {"creator": creator, "modules": {"top": top}}


def write_json(path: Path, data: Json) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(data, indent=2, sort_keys=True) + "\n")
    print(f"wrote {path}")
