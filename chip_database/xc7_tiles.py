"""The tile types of an xc7 chip database that hold one tile each, and the clock relay meshes."""

from collections import Counter
from dataclasses import dataclass, field
from typing import TYPE_CHECKING

from himbaechel_dbgen.chip import Chip, PinType, TileType

from chip_database.neighbour_fabric import N_CLK
from chip_database.prjxray import (
    CLB_TYPES,
    PipStats,
    XrayTileType,
    add_xray_pips,
    load_tile_type,
    require_tile_type,
    routing_class,
    sites_of,
    wire_type,
)
from chip_database.tile_parts import (
    create_constant_wires,
    create_io_bel,
    create_io_wires,
)
from chip_database.xc7_sites import (
    BUFG_SITES,
    RESOURCE_SITES,
    SLICE_LETTERS,
    SLICE_SITES,
    SLICE_Z_SLOTS,
    add_bufg_bel,
    add_site_bel,
    add_slice_bels,
    bel_types_of,
    site_wires,
)

if TYPE_CHECKING:
    from collections.abc import Iterable
    from pathlib import Path

N_IO = 2
N_BUFG = 32
RELAY_LANES = 12
RELAY_MESHES = ("OUT", "IN")
"""OUT carries a BUFG output to the CLBs, and IN carries an IO pad to a BUFG input.

Two meshes keep the input and output nets of a lane from competing for wires.
"""


@dataclass
class TileContents:
    """What the generator needs to know about a tile type that it has created."""

    wires: set[str]
    bels: Counter[str] = field(default_factory=Counter)
    pip_stats: PipStats = field(default_factory=PipStats)


def relay_wires(mesh: str, lane: int) -> dict[str, str]:
    """Return the wire of a relay lane at each edge of a tile."""
    return {edge: f"CLK_RELAY_{mesh}_{lane}_{edge}" for edge in "EWNS"}


def all_relay_wires() -> Iterable[str]:
    return (
        wire
        for mesh in RELAY_MESHES
        for lane in range(RELAY_LANES)
        for wire in relay_wires(mesh, lane).values()
    )


def add_relay_mesh(tt: TileType, mesh: str, lane: int) -> list[str]:
    """Join the relay wires at the four edges, so that a clock crosses a tile in one PIP."""
    wires = list(relay_wires(mesh, lane).values())
    for wire in wires:
        tt.create_wire(wire, "GCLK")
    for src in wires:
        for dst in wires:
            if src != dst:
                tt.create_pip(src, dst)
    return wires


def create_io_tile(chip: Chip, xray: Path, name: str) -> TileContents:
    """Create a tile of IOB BELs on the wires and PIPs of both prjxray IO interfaces.

    The edges of the device have tile types of their own, so that a lookahead that samples
    each tile type sees them apart. Any pad can drive any clock lane.
    """
    tt = chip.create_tile_type(name)
    pads = [f"IO{i}" for i in range(N_IO)]
    for pad in pads:
        create_io_wires(tt, pad)
    for z, pad in enumerate(pads):
        create_io_bel(tt, pad, z=z)
    for c in range(N_CLK):
        tt.create_wire(f"GCLK{c}_OUT", "GCLK")
        _join(tt, [f"{pad}_O" for pad in pads], [f"GCLK{c}_OUT"])

    interface = _add_io_interface(tt, xray)
    for index, pad in enumerate(pads):
        _join_pad_to_fabric(tt, pad, index, interface)
    for lane in range(RELAY_LANES):
        add_relay_mesh(tt, "OUT", lane)
        _join(tt, [f"{pad}_O" for pad in pads], add_relay_mesh(tt, "IN", lane))

    create_constant_wires(tt)
    for pad in pads:
        for pin in ("T", "I"):
            _join(tt, ["GND", "VCC"], [f"{pad}_{pin}"])
    tt.create_group("SWITCHBOX", "SWITCHBOX")
    return TileContents(wires=set(all_relay_wires()) | interface)


def _join(tt: TileType, sources: list[str], sinks: list[str]) -> None:
    for source in sources:
        for sink in sinks:
            tt.create_pip(source, sink)


def _add_io_interface(tt: TileType, xray: Path) -> set[str]:
    """Add the wires and PIPs of both IO interfaces, which share most wire names."""
    interface = set()
    for side in ("IO_INT_INTERFACE_L", "IO_INT_INTERFACE_R"):
        data = require_tile_type(xray, side)
        for wire in data["wires"]:
            if wire not in interface:
                tt.create_wire(wire, wire_type(wire))
                interface.add(wire)
        add_xray_pips(tt, data, classify=routing_class)
    return interface


def _join_pad_to_fabric(tt: TileType, io: str, index: int, interface: set[str]) -> None:
    """Drive LOGIC_OUTS from the pad and the pad from IMUX and BYP, which the spans reach.

    The unbuffered LOGIC_OUTS wires go straight to the next tile. The buffered path takes two
    PIPs inside the tile.
    """
    for wire in ("LOGIC_OUTS_L_B", "LOGIC_OUTS_B", "LOGIC_OUTS_L", "LOGIC_OUTS"):
        output = f"INT_INTERFACE_{wire}{index}"
        if wire.endswith("_B") or output in interface:
            tt.create_pip(f"{io}_O", output, timing_class="DELIVER")
    tt.create_pip(f"INT_INTERFACE_IMUX{index}", f"{io}_I", timing_class="DELIVER")
    tt.create_pip(f"INT_INTERFACE_BYP{index}", f"{io}_T", timing_class="DELIVER")


def create_bufg_tile(chip: Chip) -> TileContents:
    """Create the tile of the global clock buffers, which end the IN mesh and start the OUT mesh."""
    tt = chip.create_tile_type("CLK_BUFG")
    wires = set()
    for i in range(N_BUFG):
        tt.create_wire(f"BUFG{i}_I", "BUFG")
        tt.create_wire(f"BUFG{i}_O", "BUFG")
        bel = tt.create_bel(f"BUFG{i}", "BUFG", z=i)
        tt.add_bel_pin(bel, "I", f"BUFG{i}_I", PinType.INPUT)
        tt.add_bel_pin(bel, "O", f"BUFG{i}_O", PinType.OUTPUT)
        wires.update((f"BUFG{i}_I", f"BUFG{i}_O"))
    for lane in range(RELAY_LANES):
        outputs = relay_wires("OUT", lane).values()
        inputs = relay_wires("IN", lane).values()
        for wire in (*outputs, *inputs):
            tt.create_wire(wire, "GCLK")
            wires.add(wire)
        for output, input_wire in zip(outputs, inputs, strict=True):
            tt.create_pip(f"BUFG{lane}_O", output)
            tt.create_pip(input_wire, f"BUFG{lane}_I")
    create_constant_wires(tt)
    wires.update(("GND", "VCC"))
    return TileContents(wires=wires, bels=Counter({"BUFG": N_BUFG}))


def create_xray_tile(
    chip: Chip, xray: Path, name: str, *, tileconn_wires: set[str], include_bufg: bool
) -> TileContents:
    """Create a tile type from the wires, PIPs and sites of its prjxray tile type."""
    data = load_tile_type(xray, name)
    tt = chip.create_tile_type(name)
    contents = TileContents(wires=set())
    for wire in data["wires"] if data else ():
        tt.create_wire(wire, wire_type(wire))
        contents.wires.add(wire)
    for wire in tileconn_wires:
        if wire not in contents.wires:
            tt.create_wire(wire, "ROUTING")
            contents.wires.add(wire)
    if data:
        contents.pip_stats = add_xray_pips(tt, data, classify=routing_class)
    for net in ("GND", "VCC"):
        if net not in contents.wires:
            tt.create_wire(net, net, const_value=net)
    if data:
        _add_xray_bels(tt, data, contents.bels, name=name, include_bufg=include_bufg)
    return contents


def _add_xray_bels(
    tt: TileType,
    data: XrayTileType,
    bels: Counter[str],
    *,
    name: str,
    include_bufg: bool,
) -> None:
    for index, site in enumerate(data["sites"]):
        if name in CLB_TYPES and site["type"] in SLICE_SITES:
            add_slice_bels(tt, site_wires(site), z=index * SLICE_Z_SLOTS)
            bels.update(dict.fromkeys(("LUT6", "DFF", "DLATCH"), len(SLICE_LETTERS)))
    z = 0
    for site in sites_of(data, RESOURCE_SITES):
        for bel_type in bel_types_of(site["type"]):
            add_site_bel(
                tt, site, site_wires(site), z=z, bel_type=bel_type, suffix=bel_type
            )
            bels[bel_type] += 1
            z += 1
    for z, site in enumerate(sites_of(data, BUFG_SITES if include_bufg else ())):
        add_bufg_bel(tt, site, site_wires(site), z=z)
        bels["BUFG"] += 1
