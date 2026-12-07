"""Combinational loops a FABulous fabric closes from its config bits, and FASM that breaks them.

An unset config latch holds 0, so `bitStreamSpec.csv` says which input an unused mux selects.
Decoding from bits rather than FASM names also covers each state of a frame-by-frame write.
"""

from __future__ import annotations

import ast
import re
from collections import defaultdict
from collections.abc import Callable, Iterator, Mapping
from dataclasses import dataclass, field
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


Feature = Callable[[str], bool]


def _lc(on: Feature, bel: Bel, values: Mapping[Node, bool]) -> Behaviour:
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


def _mux8lut(on: Feature, bel: Bel, values: Mapping[Node, bool]) -> Behaviour:
    arcs, constants = [], {}
    for out, data in _MUX8_DATA.items():
        held = {values.get(bel.inputs[pin]) for pin in data}
        if len(held) == 1 and None not in held:
            constants[out] = held.pop()
            continue
        arcs += [(pin, out) for pin in (*data, "S0", "S1", "S2", "S3")]
    return Behaviour(tuple(arcs), constants)


def _regfile(on: Feature, bel: Bel, values: Mapping[Node, bool]) -> Behaviour:
    arcs = []
    for address, data in (("A_ADR", "AD"), ("B_ADR", "BD")):
        if not on(f"{data}_reg"):
            arcs += [
                (f"{address}{a}", f"{data}{d}") for a in range(5) for d in range(4)
            ]
    return Behaviour(tuple(arcs))


def _muladd(on: Feature, bel: Bel, values: Mapping[Node, bool]) -> Behaviour:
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
            for pin in bel.inputs
            if pin.rstrip("0123456789") in combinational
            for out in bel.outputs
        )
    )


def _arcs_only_through_external_pins(
    on: Feature, bel: Bel, values: Mapping[Node, bool]
) -> Behaviour:
    return Behaviour(())


def _every_arc(on: Feature, bel: Bel, values: Mapping[Node, bool]) -> Behaviour:
    return Behaviour(tuple((i, o) for i in bel.inputs for o in bel.outputs))


@dataclass(frozen=True)
class BelModel:
    behaviour: Callable[[Feature, Bel, Mapping[Node, bool]], Behaviour]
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
    selected = {dst: (connection.source,) for dst, connection in fabric.fixed.items()}
    for dst, inputs in fabric.muxes.items():
        tile_bits = config.get(inputs[0].tile, {})
        chosen = tuple(i.source for i in inputs if _matches(i.pattern, tile_bits))
        selected[dst] = chosen if len(chosen) == 1 else tuple(i.source for i in inputs)
    return selected


def _state(fabric: Fabric, config: Config) -> _State:
    selected = _selected(fabric, config)
    values: dict[Node, bool] = {}
    for nodes in (selected.keys(), *selected.values()):
        for node in nodes:
            wire = node.split(".", 1)[1]
            if wire in CONSTANT_WIRES:
                values[node] = CONSTANT_WIRES[wire]

    def feature_reader(bel: Bel) -> Feature:
        tile_features = fabric.features.get(bel.tile, {})
        tile_bits = config.get(bel.tile, {})

        def on(name: str) -> bool:
            pattern = tile_features.get(f"{bel.letter}.{name}")
            return pattern is not None and _matches(pattern, tile_bits)

        return on

    readers = [
        (bel, feature_reader(bel), model_of(bel.type).behaviour) for bel in fabric.bels
    ]
    behaviours: list[Behaviour] = []
    while True:
        known = len(values)
        behaviours = [behave(on, bel, values) for bel, on, behave in readers]
        for (bel, _, _), behaviour in zip(readers, behaviours, strict=True):
            for pin, value in behaviour.constants.items():
                values.setdefault(bel.outputs[pin], value)
        for dst, sources in selected.items():
            held = {values.get(src) for src in sources}
            if dst not in values and len(held) == 1 and None not in held:
                values[dst] = held.pop()
        if len(values) == known:
            break

    edges: dict[Node, set[Node]] = defaultdict(set)
    for dst, sources in selected.items():
        if dst not in values:
            for src in sources:
                edges[src].add(dst)
    arc_bels = {}
    for (bel, _, _), behaviour in zip(readers, behaviours, strict=True):
        for pin, out in behaviour.arcs:
            src, dst = bel.inputs.get(pin), bel.outputs.get(out)
            if src is None or dst is None or dst in values:
                continue
            edges[src].add(dst)
            arc_bels[(src, dst)] = bel
    return _State({n: frozenset(d) for n, d in edges.items()}, arc_bels)


def _components(edges: Mapping[Node, frozenset[Node]]) -> Iterator[list[Node]]:
    """Tarjan's strongly connected components that hold a cycle, iteratively."""
    index: dict[Node, int] = {}
    low: dict[Node, int] = {}
    stack: list[Node] = []
    on_stack: set[Node] = set()
    for root in list(edges):
        if root in index:
            continue
        index[root] = low[root] = len(index)
        stack.append(root)
        on_stack.add(root)
        work = [(root, iter(edges.get(root, ())))]
        while work:
            node, successors = work[-1]
            for succ in successors:
                if succ not in index:
                    index[succ] = low[succ] = len(index)
                    stack.append(succ)
                    on_stack.add(succ)
                    work.append((succ, iter(edges.get(succ, ()))))
                    break
                if succ in on_stack:
                    low[node] = min(low[node], index[succ])
            else:
                work.pop()
                if work:
                    parent = work[-1][0]
                    low[parent] = min(low[parent], low[node])
                if low[node] == index[node]:
                    component = []
                    while True:
                        member = stack.pop()
                        on_stack.discard(member)
                        component.append(member)
                        if member == node:
                            break
                    if len(component) > 1 or node in edges.get(node, ()):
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
        through = sorted(
            {
                f"{bel.name}:{bel.type}"
                for (src, dst), bel in state.arc_bels.items()
                if src in members and dst in members
            }
        )
        start = min(
            (src for (src, dst) in state.arc_bels if src in members and dst in members),
            default=min(members),
        )
        loops.append(Loop(members, _cycle(start, members, state.edges), tuple(through)))
    return sorted(loops, key=lambda loop: loop.cycle)


@dataclass(frozen=True)
class Patch:
    features: tuple[tuple[str, str], ...]
    """`(tile, feature)` pairs to append to the design's FASM."""
    unbroken: tuple[Loop, ...]
    """Loops with no unused BEL or mux to reconfigure, which the design itself closes."""

    def fasm(self) -> str:
        return "".join(f"{tile}.{feature}\n" for tile, feature in self.features)


def _used_nodes(fabric: Fabric, design: FasmConfig) -> set[Node]:
    connections = [(dst, i) for dst, inputs in fabric.muxes.items() for i in inputs]
    connections += list(fabric.fixed.items())
    return {
        node
        for dst, connection in connections
        if (connection.tile, connection.feature) in design.enabled
        for node in (dst, connection.source)
    }


def _bel_is_used(bel: Bel, used: set[Node], design: FasmConfig) -> bool:
    return any(
        node in used for node in (*bel.inputs.values(), *bel.outputs.values())
    ) or any(
        tile == bel.tile and feature.startswith(f"{bel.letter}.")
        for tile, feature in design.enabled
    )


def patch_loops(fabric: Fabric, design: FasmConfig) -> Patch:
    """FASM on resources `design` leaves unused that breaks every loop it can.

    Sets breaker features on unused BELs of a loop, else re-points one unused mux to an
    input its output cannot reach; neither adds a cycle, so the rounds terminate.
    """
    used = _used_nodes(fabric, design)
    bel_outputs = {node for bel in fabric.bels for node in bel.outputs.values()}
    unused_bels: dict[Node, list[Bel]] = defaultdict(list)
    for bel in fabric.bels:
        if not _bel_is_used(bel, used, design):
            for node in bel.outputs.values():
                unused_bels[node].append(bel)
    bel_features: list[tuple[str, str]] = []
    repointed: dict[Node, MuxInput] = {}

    def config() -> dict[str, dict[int, bool]]:
        bits = {tile: dict(tile_bits) for tile, tile_bits in design.bits.items()}
        for tile, feature in bel_features:
            bits.setdefault(tile, {}).update(fabric.features[tile][feature])
        for choice in repointed.values():
            bits.setdefault(choice.tile, {}).update(choice.pattern)
        return bits

    while True:
        bits = config()
        state = _state(fabric, bits)
        edges = {node: set(succs) for node, succs in state.edges.items()}
        unbroken = []
        progressed = False
        for loop in _loops(state):
            fix = _bel_fix(loop, unused_bels, fabric, bel_features)
            if fix:
                bel_features += fix
                progressed = True
                continue
            choice = _mux_fix(loop, fabric, used, bel_outputs, edges)
            if choice is None:
                unbroken.append(loop)
                continue
            dst, chosen = choice
            _repoint_edge(edges, fabric.muxes[dst], dst, chosen.source)
            repointed[dst] = chosen
            progressed = True
        if not progressed:
            features = bel_features + [(i.tile, i.feature) for i in repointed.values()]
            return Patch(tuple(features), tuple(unbroken))


def _bel_fix(
    loop: Loop,
    unused_bels: Mapping[Node, list[Bel]],
    fabric: Fabric,
    applied: list[tuple[str, str]],
) -> list[tuple[str, str]]:
    names = {entry.split(":", 1)[0] for entry in loop.bels}
    fix = []
    for node in sorted(loop.nodes):
        for bel in unused_bels.get(node, ()):
            if bel.name not in names:
                continue
            for breaker in model_of(bel.type).breakers:
                feature = (bel.tile, f"{bel.letter}.{breaker}")
                if (
                    feature[1] in fabric.features.get(bel.tile, {})
                    and feature not in applied + fix
                ):
                    fix.append(feature)
    return fix


def _repoint_edge(
    edges: dict[Node, set[Node]], inputs: tuple[MuxInput, ...], dst: Node, source: Node
) -> None:
    for mux_input in inputs:
        edges.get(mux_input.source, set()).discard(dst)
    edges.setdefault(source, set()).add(dst)


def _transient_risk(
    mux_input: MuxInput, bel_outputs: set[Node]
) -> tuple[bool, bool, Node]:
    is_constant = mux_input.source.split(".", 1)[1] in CONSTANT_WIRES
    return (not is_constant, mux_input.source in bel_outputs, mux_input.source)


def _reachable(start: Node, edges: Mapping[Node, set[Node]]) -> set[Node]:
    seen = {start}
    frontier = [start]
    while frontier:
        node = frontier.pop()
        for succ in edges.get(node, ()):
            if succ not in seen:
                seen.add(succ)
                frontier.append(succ)
    return seen


def _mux_fix(
    loop: Loop,
    fabric: Fabric,
    used: set[Node],
    bel_outputs: set[Node],
    edges: Mapping[Node, set[Node]],
) -> tuple[Node, MuxInput] | None:
    for dst in loop.cycle[1:]:
        inputs = fabric.muxes.get(dst)
        if inputs is None or dst in used:
            continue
        downstream = _reachable(dst, edges)
        candidates = [i for i in inputs if i.source not in downstream]
        candidates.sort(key=lambda i: _transient_risk(i, bel_outputs))
        if candidates:
            return dst, candidates[0]
    return None


def frame_steps(
    old: Config, new: Config, frame_bits: int
) -> Iterator[tuple[tuple[int, int], Config]]:
    """`((column, frame), state)` after each frame write that changes a bit of `old` toward `new`.

    `bit_gen` writes columns left to right and frames 0 upward; spec bit `p` is in frame
    `p // frame_bits`.
    """
    changed: dict[tuple[int, int], list[tuple[str, int]]] = defaultdict(list)
    for tile in set(old) | set(new):
        column = int(re.match(r"X(\d+)", tile)[1])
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
