"""Generate a chipdb with real xc7a50t routing from Project X-Ray and simple LUT6/DFF/IOB BELs."""

import argparse
from collections import Counter
from pathlib import Path

from himbaechel_dbgen.chip import Chip, PinType, TileType

from chip_database.prjxray import (
    CLB_TYPES,
    INT_TYPES,
    TileConnection,
    XrayTileType,
    add_xray_pips,
    load_tile_type,
    load_tileconn,
    load_tilegrid,
)
from chip_database.tile_parts import (
    create_null_tile,
    open_chip,
    set_pip_timing,
    write_chip,
)
from chip_database.xc7_nodes import Grid, WireAt, add_nodes
from chip_database.xc7_sites import LUT_INPUTS, SLICE_LETTERS

N_IO = 2

IO_TYPES = {
    "LIOB33",
    "RIOB33",
    "LIOB33_SING",
    "RIOB33_SING",
    *(
        f"{side}IOI3{kind}"
        for side in "LR"
        for kind in ("", "_SING", "_TBYTESRC", "_TBYTETERM")
    ),
}
ROUTING_TYPES = {
    *INT_TYPES,
    "INT_FEEDTHRU_1",
    "INT_FEEDTHRU_2",
    *(
        f"{column}INT_INTERFACE_{side}"
        for column in ("", "BRAM_", "IO_")
        for side in "LR"
    ),
}
KIND_OF = {
    **dict.fromkeys(CLB_TYPES, "CLB"),
    **dict.fromkeys(IO_TYPES, "IO"),
    **dict.fromkeys(ROUTING_TYPES, "INT"),
}

PIP_DELAYS_PS = {"TILE_ROUTING": 100, "PSEUDO": 30, "PASS": 200}


def create_routing_tile(chip: Chip, name: str, data: XrayTileType) -> None:
    """Create a tile type with real Xilinx routing and the simple BELs of its kind."""
    tt = chip.create_tile_type(name)
    wires = sorted(data["wires"])
    for wire in wires:
        net = next((net for net in ("GND", "VCC") if net in wire), None)
        if net is None:
            tt.create_wire(wire, "ROUTING")
        else:
            tt.create_wire(wire, net, const_value=net)
    add_xray_pips(tt, data, classify=lambda _: "TILE_ROUTING")
    if KIND_OF[name] == "CLB":
        add_logic_bels(tt, wires)
    elif KIND_OF[name] == "IO":
        add_io_bels(tt, wires)


def add_logic_bels(tt: TileType, wires: list[str]) -> None:
    """Add LUT6 and DFF BELs on the wires `<slice>_A1`, `<slice>_A` and `<slice>_AQ`."""
    present = set(wires)
    slices = {
        wire.removesuffix(f"_{letter}1")
        for wire in wires
        for letter in SLICE_LETTERS
        if wire.endswith(f"_{letter}1")
    }
    z = 0
    for prefix in sorted(slices):
        for letter in SLICE_LETTERS:
            name = f"{prefix}_{letter}"
            inputs = [f"{name}{j}" for j in range(1, LUT_INPUTS + 1)]
            if not present.issuperset((name, f"{name}Q", *inputs)):
                continue
            lut = tt.create_bel(f"{name}_LUT", "LUT6", z=z)
            for j, wire in enumerate(inputs):
                tt.add_bel_pin(lut, f"I[{j}]", wire, PinType.INPUT)
            tt.add_bel_pin(lut, "F", name, PinType.OUTPUT)

            tt.create_wire(f"{name}_FFDATA", "FF_DATA")
            tt.create_pip(name, f"{name}_FFDATA")
            ff = tt.create_bel(f"{name}_FF", "DFF", z=z + 1)
            tt.add_bel_pin(ff, "D", f"{name}_FFDATA", PinType.INPUT)
            tt.add_bel_pin(ff, "Q", f"{name}Q", PinType.OUTPUT)
            if f"{prefix}_CLK" in present:
                tt.add_bel_pin(ff, "CLK", f"{prefix}_CLK", PinType.INPUT)
            z += 2


def add_io_bels(tt: TileType, wires: list[str]) -> None:
    logic_outs = [wire for wire in wires if "LOGIC_OUTS" in wire]
    imuxes = [wire for wire in wires if "IMUX" in wire]
    for i in range(N_IO):
        io = f"IO{i}"
        for pin in ("I", "O", "PAD"):
            tt.create_wire(f"{io}_{pin}", f"IO_{pin}")
        for imux in imuxes[i : i + 1]:
            tt.create_pip(imux, f"{io}_I")
        for logic_out in logic_outs[i : i + 1]:
            tt.create_pip(f"{io}_O", logic_out)
        bel = tt.create_bel(io, "IOB", z=i)
        tt.add_bel_pin(bel, "I", f"{io}_I", PinType.INPUT)
        tt.add_bel_pin(bel, "O", f"{io}_O", PinType.OUTPUT)
        tt.add_bel_pin(bel, "PAD", f"{io}_PAD", PinType.INOUT)


def pair_nodes(
    grid: Grid, tileconn: list[TileConnection], tiles: dict[str, XrayTileType]
) -> list[list[WireAt]]:
    """Return one node for each tileconn pair whose two wires are still free."""
    used: set[WireAt] = set()
    nodes = []
    for conn in tileconn:
        if conn.a not in tiles or conn.b not in tiles:
            continue
        a_wires, b_wires = tiles[conn.a]["wires"], tiles[conn.b]["wires"]
        pairs = [(a, b) for a, b in conn.wire_pairs if a in a_wires and b in b_wires]
        for x, y in grid.places[conn.a]:
            if grid.type_at(x + conn.dx, y + conn.dy) != conn.b:
                continue
            for wire_a, wire_b in pairs:
                node = [(x, y, wire_a), (x + conn.dx, y + conn.dy, wire_b)]
                if used.isdisjoint(node):
                    used.update(node)
                    nodes.append(node)
        if pairs and nodes and len(nodes) % 100000 == 0:
            print(f"  {len(nodes)} nodes...")
    return nodes


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Generate chipdb with real XC7 routing + simple BELs"
    )
    parser.add_argument("output", help="Output .bba file path")
    parser.add_argument(
        "--xray", type=Path, required=True, help="Path to prjxray-db/artix7"
    )
    for name in ("tilegrid", "tileconn"):
        parser.add_argument(
            f"--{name}", type=Path, required=True, help=f"Path to {name}.json"
        )
    args = parser.parse_args()

    grid = Grid.of(load_tilegrid(args.tilegrid))
    print(f"Grid: {grid.width}x{grid.height}")
    chip = open_chip("xc7_routing", "XC7A50T", width=grid.width, height=grid.height)
    used_types = set(grid.types.values())
    print(f"Unique tile types: {len(used_types)}")

    create_null_tile(chip)
    tiles = {}
    for name in sorted(used_types & KIND_OF.keys()):
        data = load_tile_type(args.xray, name)
        if data is None:
            continue
        create_routing_tile(chip, name, data)
        tiles[name] = data
        print(
            f"  {name} [{KIND_OF[name]}]: {len(data['wires'])} wires, {len(data['pips'])} pips"
        )

    placed: Counter[str] = Counter()
    for y in range(grid.height):
        for x in range(grid.width):
            name = grid.types.get((x, y), "NULL")
            chip.set_tile_type(x, y, name if name in tiles else "NULL")
            placed[KIND_OF[name] if name in tiles else "NULL"] += 1
    counts = ", ".join(
        f"{placed[kind]} {kind}" for kind in ("CLB", "IO", "INT", "NULL")
    )
    print(f"\nGrid assignment: {counts}")

    print("Creating inter-tile routing nodes...")
    nodes = pair_nodes(grid, load_tileconn(args.tileconn), tiles)
    add_nodes(chip, nodes)
    print(f"Created {len(nodes)} inter-tile routing nodes")

    set_pip_timing(
        chip, {name: (delay, 5000, 1000) for name, delay in PIP_DELAYS_PS.items()}
    )
    write_chip(chip, args.output)
    print(f"\nWrote {args.output}")


if __name__ == "__main__":
    main()
