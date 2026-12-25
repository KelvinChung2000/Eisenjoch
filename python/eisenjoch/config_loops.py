"""Combinational loops a FABulous fabric closes from its config bits, and breaking them.

An unset config latch holds 0, so `bitStreamSpec.csv` says which input an unused mux selects.
Decoding from bits rather than FASM names also covers each state of a frame-by-frame write.
"""

from __future__ import annotations

import ast
import re
from collections import defaultdict
from collections.abc import Callable, Iterable, Iterator, Mapping, Sequence
from dataclasses import dataclass, field
from itertools import chain
from typing import TYPE_CHECKING, Protocol

if TYPE_CHECKING:
    from pathlib import Path

Node = str
"""A routing node, `X<x>Y<y>.<wire>`, the name `pips.txt` and `bel.v2.txt` use."""

Pattern = Mapping[int, bool]
"""Config bit position within a tile to the value a feature writes there."""

CONSTANT_WIRES = {"GND0": False, "VCC0": True}
CARRY_IN_SELECT_BY_FABRIC = ("I0mux", "IOmux")


class ConfigLoopError(ValueError):
    """Fabric files or FASM that the check cannot interpret."""


@dataclass(frozen=True)
class MuxInput:
    source: Node
    tile: str
    feature: str
    pattern: Pattern


@dataclass(frozen=True)
class Bel:
    tile: str
    letter: str
    type: str
    inputs: Mapping[str, Node]
    outputs: Mapping[str, Node]

    @property
    def name(self) -> str:
        return f"{self.tile}.{self.letter}"


@dataclass(frozen=True)
class Fabric:
    """Routing graph and config bit layout of one FABulous fabric."""

    fixed: Mapping[Node, MuxInput]
    """Destination to the one connection into it that has no config bits."""
    muxes: Mapping[Node, tuple[MuxInput, ...]]
    bels: tuple[Bel, ...]
    features: Mapping[str, Mapping[str, Pattern]]
    """Tile to feature to pattern, as `bitStreamSpec.csv` lists them."""


Config = Mapping[str, Mapping[int, bool]]
"""Tile to the config bits that hold 1 or a written 0; a missing bit holds 0."""


@dataclass(frozen=True)
class Behaviour:
    arcs: tuple[tuple[str, str], ...]
    """Input pin to output pin pairs the configuration makes combinational."""
    constants: Mapping[str, bool] = field(default_factory=dict)
    """Output pins the configuration ties to a fixed value."""


@dataclass(frozen=True)
class BelState:
    bel: Bel
    on: Callable[[str], bool]
    """Whether the configuration sets a feature of the BEL."""
    values: Mapping[Node, bool]


def _lc(state: BelState) -> Behaviour:
    on = state.on
    arcs = [(pin, "Co") for pin in ("Ci", "I1", "I2")]
    if on("FF"):
        return Behaviour(tuple(arcs))
    init = [on("INIT" if i == 0 else f"INIT[{i}]") for i in range(16)]
    carry_in = any(on(name) for name in CARRY_IN_SELECT_BY_FABRIC)
    lut_inputs = ["Ci" if carry_in else "I0", "I1", "I2", "I3"]
    live = [
        pin
        for bit, pin in enumerate(lut_inputs)
        if any(init[i] != init[i ^ (1 << bit)] for i in range(16))
    ]
    if not live:
        return Behaviour(tuple(arcs), {"O": init[0]})
    return Behaviour(tuple(arcs + [(pin, "O") for pin in live]))


_MUX8_DATA = {"M_AB": "AB", "M_AD": "ABCD", "M_EF": "EF", "M_AH": "ABCDEFGH"}


def _mux8lut(state: BelState) -> Behaviour:
    arcs, constants = [], {}
    for out, data in _MUX8_DATA.items():
        held = _common_value((state.bel.inputs[pin] for pin in data), state.values)
        if held is None:
            arcs += [(pin, out) for pin in (*data, "S0", "S1", "S2", "S3")]
        else:
            constants[out] = held
    return Behaviour(tuple(arcs), constants)


def _regfile(state: BelState) -> Behaviour:
    arcs = []
    for address, data in (("A_ADR", "AD"), ("B_ADR", "BD")):
        if not state.on(f"{data}_reg"):
            arcs += [
                (f"{address}{a}", f"{data}{d}") for a in range(5) for d in range(4)
            ]
    return Behaviour(tuple(arcs))


def _muladd(state: BelState) -> Behaviour:
    on = state.on
    if on("ACCout"):
        return Behaviour(())
    combinational = [
        port
        for port, registered in (
            ("A", on("A_reg")),
            ("B", on("B_reg")),
            ("C", on("C_reg") or on("ACC")),
        )
        if not registered
    ]
    return Behaviour(
        tuple(
            (pin, out)
            for pin in state.bel.inputs
            if pin.rstrip("0123456789") in combinational
            for out in state.bel.outputs
        )
    )


def _arcs_only_through_external_pins(_: BelState) -> Behaviour:
    return Behaviour(())


def _every_arc(state: BelState) -> Behaviour:
    bel = state.bel
    return Behaviour(tuple((i, o) for i in bel.inputs for o in bel.outputs))


@dataclass(frozen=True)
class BelModel:
    behaviour: Callable[[BelState], Behaviour]
    breakers: tuple[str, ...] = ()
    """Features that leave no combinational arc when set on a BEL no design uses."""


BEL_MODELS: dict[str, BelModel] = {
    "FABULOUS_LC": BelModel(_lc),
    "MUX8LUT_frame_config_mux": BelModel(_mux8lut),
    "RegFile_32x4": BelModel(_regfile, ("AD_reg", "BD_reg")),
    "MULADD": BelModel(_muladd, ("ACCout",)),
    "IO_1_bidirectional_frame_config_pass": BelModel(_arcs_only_through_external_pins),
    "InPass4_frame_config": BelModel(_arcs_only_through_external_pins),
    "InPass4_frame_config_mux": BelModel(_arcs_only_through_external_pins),
    "OutPass4_frame_config": BelModel(_arcs_only_through_external_pins),
    "OutPass4_frame_config_mux": BelModel(_arcs_only_through_external_pins),
    "Config_access": BelModel(_arcs_only_through_external_pins),
}
"""Behaviour of the BEL types whose RTL was read. Any other type is taken as fully combinational."""


def model_of(bel_type: str) -> BelModel:
    return BEL_MODELS.get(bel_type, BelModel(_every_arc))


def _parse_pattern(text: str, where: str) -> dict[int, bool]:
    try:
        raw = ast.literal_eval(text.strip().strip('"'))
    except (ValueError, SyntaxError) as error:
        raise ConfigLoopError(f"{where} has an unreadable bit map '{text}'.") from error
    if not isinstance(raw, dict) or not all(v in ("0", "1") for v in raw.values()):
        raise ConfigLoopError(f"{where} maps bits to values other than '0' and '1'.")
    return {int(pos): value == "1" for pos, value in raw.items()}


def load_bitstream_spec(path: Path) -> dict[str, dict[str, dict[int, bool]]]:
    """Feature patterns per tile from FABulous's `bitStreamSpec.csv`.

    Fails on a feature line before the first tile header or an unreadable bit map.
    """
    spec: dict[str, dict[str, dict[int, bool]]] = {}
    tile = None
    for number, line in enumerate(path.read_text().splitlines(), 1):
        if re.fullmatch(r"X\d+Y\d+", line):
            tile = line
            spec[tile] = {}
        elif line:
            if tile is None:
                raise ConfigLoopError(
                    f"{path}:{number} lists a feature before any tile header."
                )
            feature, _, bits = line.partition(",")
            spec[tile][feature] = _parse_pattern(bits, f"{path}:{number}")
    return spec


def load_fabric(pips: Path, bels: Path, spec: Path) -> Fabric:
    """The fabric that `pips.txt`, `bel.v2.txt` and `bitStreamSpec.csv` describe.

    Fails when a pip has no spec entry, when a node has both a fixed and a muxed
    driver, or when a mux does not have exactly one all-zero input.
    """
    features = load_bitstream_spec(spec)
    drivers: dict[Node, list[MuxInput]] = defaultdict(list)
    for number, line in enumerate(pips.read_text().splitlines(), 1):
        if not line or line.startswith("#"):
            continue
        src_tile, src, dst_tile, dst, _delay, feature = line.split(",")
        pattern = features.get(src_tile, {}).get(feature)
        if pattern is None:
            raise ConfigLoopError(
                f"{pips}:{number} pip {src_tile}.{feature} has no entry in {spec}. "
                "Regenerate both from the same fabric."
            )
        drivers[f"{dst_tile}.{dst}"].append(
            MuxInput(f"{src_tile}.{src}", src_tile, feature, pattern)
        )

    fixed, muxes = {}, {}
    for dst, inputs in drivers.items():
        unconfigured = [i for i in inputs if not i.pattern]
        if unconfigured and len(inputs) > 1:
            raise ConfigLoopError(
                f"{dst} has a connection without config bits beside other drivers."
            )
        if unconfigured:
            fixed[dst] = unconfigured[0]
            continue
        if sum(not any(i.pattern.values()) for i in inputs) != 1:
            raise ConfigLoopError(
                f"Mux {dst} does not have exactly one input selected by all-zero config bits."
            )
        muxes[dst] = tuple(inputs)

    return Fabric(fixed, muxes, tuple(_load_bels(bels)), features)


def _load_bels(path: Path) -> Iterator[Bel]:
    current = None
    for line in path.read_text().splitlines():
        fields = line.split(",")
        if fields[0] == "BelBegin":
            current = (fields[1], fields[2], fields[3], {}, {})
        elif current is not None and fields[0] in ("I", "O"):
            current[3 if fields[0] == "I" else 4][fields[1]] = fields[2]
        elif current is not None and fields[0] == "BelEnd":
            yield Bel(*current)
            current = None


@dataclass(frozen=True)
class FasmConfig:
    bits: Config
    enabled: frozenset[tuple[str, str]]
    """Every `(tile, feature)` the FASM names, fixed connections included."""


_FASM_LINE = re.compile(
    r"(?P<tile>X\d+Y\d+)\.(?P<feature>[^\s\[=]+)(?:\[(?P<hi>\d+):(?P<lo>\d+)\])?(?:\s*=\s*(?P<value>\S+))?"
)


def _fasm_value(text: str, width: int, where: str) -> int:
    match = re.fullmatch(r"(?:(\d+)'([bhd]))?([0-9a-fA-F_]+)", text)
    if match is None:
        raise ConfigLoopError(
            f"{where} has a value '{text}' that is not a FASM integer."
        )
    base = {"b": 2, "h": 16, "d": 10, None: 10}[match[2]]
    value = int(match[3].replace("_", ""), base)
    if value >> width:
        raise ConfigLoopError(f"{where} sets {value} in a {width}-bit range.")
    return value


def parse_fasm(text: str, fabric: Fabric) -> FasmConfig:
    """Config bits that `text` writes; `F[hi:lo] = v` sets `F[i]` per 1 bit, `F` for bit 0.

    Fails on a feature the spec does not list, which `bit_gen` would not program either.
    """
    bits: dict[str, dict[int, bool]] = defaultdict(dict)
    enabled = set()
    for number, raw in enumerate(text.splitlines(), 1):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        match = _FASM_LINE.fullmatch(line)
        if match is None:
            raise ConfigLoopError(
                f"FASM line {number} '{raw}' is not 'tile.feature[hi:lo] = value'."
            )
        tile, feature = match["tile"], match["feature"]
        names = []
        if match["hi"] is None:
            if match["value"] is None or _fasm_value(
                match["value"], 1, f"FASM line {number}"
            ):
                names.append(feature)
        else:
            lo, hi = int(match["lo"]), int(match["hi"])
            value = _fasm_value(
                match["value"] or "1", hi - lo + 1, f"FASM line {number}"
            )
            for i in range(lo, hi + 1):
                if value >> (i - lo) & 1:
                    indexed = f"{feature}[{i}]"
                    names.append(
                        indexed
                        if i or indexed in fabric.features.get(tile, {})
                        else feature
                    )
        for name in names:
            pattern = fabric.features.get(tile, {}).get(name)
            if pattern is None:
                raise ConfigLoopError(
                    f"FASM line {number} sets {tile}.{name}, which the bitstream spec does not list."
                )
            bits[tile].update(pattern)
            enabled.add((tile, name))
    return FasmConfig(bits, frozenset(enabled))


@dataclass(frozen=True)
class Loop:
    nodes: frozenset[Node]
    cycle: tuple[Node, ...]
    """One closed path through the loop, first node repeated at the end."""
    bels: tuple[str, ...]
    """`tile.letter:type` of each BEL whose arcs the loop runs through."""

    @property
    def routing_only(self) -> bool:
        """A ring of muxes and wires only, which latches a value instead of oscillating."""
        return not self.bels


def _matches(pattern: Pattern, bits: Mapping[int, bool]) -> bool:
    return all(bits.get(pos, False) == value for pos, value in pattern.items())


@dataclass(frozen=True)
class _State:
    edges: Mapping[Node, frozenset[Node]]
    arc_bels: Mapping[tuple[Node, Node], Bel]


def _selected(fabric: Fabric, config: Config) -> dict[Node, tuple[Node, ...]]:
    """Destination to the sources it may follow; more than one for an undefined control code."""
    selected: dict[Node, tuple[Node, ...]] = {
        dst: (connection.source,) for dst, connection in fabric.fixed.items()
    }
    for dst, inputs in fabric.muxes.items():
        tile_bits = config.get(inputs[0].tile, {})
        chosen = tuple(i.source for i in inputs if _matches(i.pattern, tile_bits))
        selected[dst] = chosen if len(chosen) == 1 else tuple(i.source for i in inputs)
    return selected


def _configured(
    fabric: Fabric, config: Config, bel: Bel, values: Mapping[Node, bool]
) -> BelState:
    tile_features = fabric.features.get(bel.tile, {})
    tile_bits = config.get(bel.tile, {})

    def on(name: str) -> bool:
        pattern = tile_features.get(f"{bel.letter}.{name}")
        return pattern is not None and _matches(pattern, tile_bits)

    return BelState(bel=bel, on=on, values=values)


def _common_value(nodes: Iterable[Node], values: Mapping[Node, bool]) -> bool | None:
    """Return the value that every node holds, or `None` if one is open or two differ."""
    held = {values.get(node) for node in nodes}
    return held.pop() if len(held) == 1 else None


def _settle(
    selected: Mapping[Node, tuple[Node, ...]],
    readers: Sequence[BelState],
    values: dict[Node, bool],
) -> list[Behaviour]:
    """Spread constants through BELs and muxes into *values* until none changes."""
    while True:
        known = len(values)
        behaviours = [model_of(r.bel.type).behaviour(r) for r in readers]
        for reader, behaviour in zip(readers, behaviours, strict=True):
            for pin, value in behaviour.constants.items():
                values.setdefault(reader.bel.outputs[pin], value)
        for dst, sources in selected.items():
            held = _common_value(sources, values)
            if held is not None:
                values.setdefault(dst, held)
        if len(values) == known:
            return behaviours


def _state(fabric: Fabric, config: Config) -> _State:
    selected = _selected(fabric, config)
    values: dict[Node, bool] = {}
    for node in (*selected, *chain.from_iterable(selected.values())):
        wire = node.split(".", 1)[1]
        if wire in CONSTANT_WIRES:
            values[node] = CONSTANT_WIRES[wire]
    readers = [_configured(fabric, config, bel, values) for bel in fabric.bels]
    behaviours = _settle(selected, readers, values)

    edges: dict[Node, set[Node]] = defaultdict(set)
    for dst, sources in selected.items():
        if dst not in values:
            for src in sources:
                edges[src].add(dst)
    arc_bels = {}
    for reader, behaviour in zip(readers, behaviours, strict=True):
        bel = reader.bel
        for pin, out in behaviour.arcs:
            src, dst = bel.inputs.get(pin), bel.outputs.get(out)
            if src is None or dst is None or dst in values:
                continue
            edges[src].add(dst)
            arc_bels[src, dst] = bel
    return _State({n: frozenset(d) for n, d in edges.items()}, arc_bels)


def _pop_through(stack: list[Node], node: Node) -> list[Node]:
    popped = [stack.pop()]
    while popped[-1] != node:
        popped.append(stack.pop())
    return popped


def _components(edges: Mapping[Node, frozenset[Node]]) -> Iterator[list[Node]]:
    """Strongly connected components that hold a cycle."""
    for component in _strong_components(edges):
        if len(component) > 1 or component[0] in edges.get(component[0], ()):
            yield component


def _strong_components(edges: Mapping[Node, frozenset[Node]]) -> Iterator[list[Node]]:
    """Tarjan's algorithm, iteratively."""
    index: dict[Node, int] = {}
    low: dict[Node, int] = {}
    stack: list[Node] = []
    on_stack: set[Node] = set()
    work: list[tuple[Node, Iterator[Node]]] = []

    def visit(node: Node) -> None:
        index[node] = low[node] = len(index)
        stack.append(node)
        on_stack.add(node)
        work.append((node, iter(edges.get(node, ()))))

    for root in list(edges):
        if root not in index:
            visit(root)
        while work:
            node, successors = work[-1]
            for succ in successors:
                if succ not in index:
                    visit(succ)
                    break
                if succ in on_stack:
                    low[node] = min(low[node], index[succ])
            else:
                work.pop()
                if work:
                    parent = work[-1][0]
                    low[parent] = min(low[parent], low[node])
                if low[node] == index[node]:
                    component = _pop_through(stack, node)
                    on_stack.difference_update(component)
                    yield component


def _cycle(
    start: Node, members: frozenset[Node], edges: Mapping[Node, frozenset[Node]]
) -> tuple[Node, ...]:
    parent: dict[Node, Node] = {}
    frontier = [start]
    while frontier:
        following = []
        for node in frontier:
            for succ in sorted(edges.get(node, ())):
                if succ not in members:
                    continue
                if succ == start:
                    path = [node]
                    while path[-1] != start:
                        path.append(parent[path[-1]])
                    return (start, *reversed(path[:-1]), start)
                if succ not in parent:
                    parent[succ] = node
                    following.append(succ)
        frontier = following
    raise AssertionError(f"{start} lies on no cycle of its own component")


def find_loops(fabric: Fabric, config: Config) -> list[Loop]:
    """Combinational loops of `fabric` with its config latches holding `config`."""
    return _loops(_state(fabric, config))


def _loops(state: _State) -> list[Loop]:
    loops = []
    for component in _components(state.edges):
        members = frozenset(component)
        through = sorted(f"{bel.name}:{bel.type}" for bel in _bels_on(members, state))
        start = min(
            (src for (src, dst) in state.arc_bels if src in members and dst in members),
            default=min(members),
        )
        loops.append(Loop(members, _cycle(start, members, state.edges), tuple(through)))
    return sorted(loops, key=lambda loop: loop.cycle)


def frame_steps(
    old: Config, new: Config, frame_bits: int
) -> Iterator[tuple[tuple[int, int], Config]]:
    """`((column, frame), state)` after each frame write that changes a bit of `old` toward `new`.

    `bit_gen` writes columns left to right and frames 0 upward; spec bit `p` is in frame
    `p // frame_bits`.
    """
    changed: dict[tuple[int, int], list[tuple[str, int]]] = defaultdict(list)
    for tile in set(old) | set(new):
        column = int(tile.removeprefix("X").partition("Y")[0])
        for pos in set(old.get(tile, {})) | set(new.get(tile, {})):
            if old.get(tile, {}).get(pos, False) != new.get(tile, {}).get(pos, False):
                changed[(column, pos // frame_bits)].append((tile, pos))
    state = {tile: dict(tile_bits) for tile, tile_bits in old.items()}
    for step in sorted(changed):
        for tile, pos in changed[step]:
            state.setdefault(tile, {})[pos] = new.get(tile, {}).get(pos, False)
        yield step, {tile: dict(tile_bits) for tile, tile_bits in state.items()}


def transient_loops(
    fabric: Fabric, old: Config, new: Config, frame_bits: int
) -> list[tuple[tuple[int, int], Loop]]:
    """Loops present part-way through writing `new` over `old` but in neither end state.

    Assumes the latches hold `old`, which a first configuration after power-up breaks.
    """
    settled = {
        loop.nodes for loop in (*find_loops(fabric, old), *find_loops(fabric, new))
    }
    found = []
    for step, state in frame_steps(old, new, frame_bits):
        found += [
            (step, loop)
            for loop in find_loops(fabric, state)
            if loop.nodes not in settled
        ]
    return found


def unmodelled_types(fabric: Fabric) -> list[str]:
    return sorted({bel.type for bel in fabric.bels if bel.type not in BEL_MODELS})


def describe(loop: Loop, limit: int = 12) -> str:
    kind = "routing ring" if loop.routing_only else "through " + ", ".join(loop.bels)
    path = " -> ".join(loop.cycle[:limit]) + (
        " -> ..." if len(loop.cycle) > limit else ""
    )
    return f"{len(loop.nodes)} nodes, {kind}\n    {path}"


GROUND_NET = "$PACKER_GND_NET"


class RoutedDesign(Protocol):
    """The part of `eisenjoch.Context` that `break_loops` drives."""

    def fasm_text(self) -> str: ...

    def configure_unused_bel(self, bel: str, *, features: list[str]) -> bool: ...

    def tie_off(self, net: str, *, wires: list[str]) -> str: ...


@dataclass(frozen=True)
class LoopBreaks:
    registered: tuple[str, ...]
    """`tile.letter` of each unused BEL whose breaker features `break_loops` set."""
    tied: tuple[Node, ...]
    """Mux outputs `break_loops` routed GND onto."""


def break_loops(design: RoutedDesign, fabric: Fabric) -> LoopBreaks:
    """Break every loop the routed design closes at rest, decoding its FASM once per round.

    On each loop, set the breaker features of every unused BEL it runs through, then route GND
    onto mux outputs until no cycle is left. Raises ConfigLoopError naming a loop no free chain
    from a GND0 wire reaches, or one that closes again through an earlier tie-off.
    """
    registered: list[str] = []
    tied: list[Node] = []
    while True:
        state = _state(fabric, parse_fasm(design.fasm_text(), fabric).bits)
        loops = _loops(state)
        if not loops:
            return LoopBreaks(tuple(registered), tuple(tied))
        earlier = set(tied)
        for loop in loops:
            edges = {node: state.edges[node] & loop.nodes for node in loop.nodes}
            for bel in _bels_on(loop.nodes, state):
                breakers = list(model_of(bel.type).breakers)
                if breakers and design.configure_unused_bel(
                    f"{bel.tile}/{bel.letter}", features=breakers
                ):
                    registered.append(bel.name)
                    edges = {
                        src: frozenset(
                            dst
                            for dst in dsts
                            if state.arc_bels.get((src, dst)) is not bel
                        )
                        for src, dsts in edges.items()
                    }
            edges = _cyclic(edges)
            while edges:
                node = _tie(design, fabric, loop, edges)
                if node in earlier:
                    raise ConfigLoopError(
                        f"GND already holds {node}, yet this loop closes: {describe(loop)}"
                    )
                tied.append(node)
                edges = _cyclic({src: dsts - {node} for src, dsts in edges.items()})


def _bels_on(nodes: frozenset[Node], state: _State) -> list[Bel]:
    on_loop = {
        bel.name: bel
        for (src, dst), bel in state.arc_bels.items()
        if src in nodes and dst in nodes
    }
    return [on_loop[name] for name in sorted(on_loop)]


def _cyclic(edges: Mapping[Node, frozenset[Node]]) -> dict[Node, frozenset[Node]]:
    live = {member for cycle in _components(edges) for member in cycle}
    return {member: edges[member] & live for member in live}


def _tie(
    design: RoutedDesign,
    fabric: Fabric,
    loop: Loop,
    edges: Mapping[Node, frozenset[Node]],
) -> Node:
    wires = [
        node.replace(".", "/", 1) for node in sorted(edges) if node in fabric.muxes
    ]
    try:
        return design.tie_off(GROUND_NET, wires=wires).replace("/", ".", 1)
    except RuntimeError as error:
        raise ConfigLoopError(f"{error}\n  on the loop {describe(loop)}") from error
