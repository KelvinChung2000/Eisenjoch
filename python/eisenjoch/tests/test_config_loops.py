from pathlib import Path

import pytest
from eisenjoch.config_loops import (
    ConfigLoopError,
    Fabric,
    LoopBreaks,
    break_loops,
    find_loops,
    load_fabric,
    parse_fasm,
    transient_loops,
)
from eisenjoch.config_loops_cli import app
from typer.testing import CliRunner

LUT_INIT_BITS = {
    ("INIT" if i == 0 else f"INIT[{i}]"): {100 + i: "1"} for i in range(16)
}


def write_fabric(
    root: Path,
    pips: list[str],
    bels: list[tuple[str, str, list[str], list[str]]],
    features: dict[str, dict[int, str]],
) -> tuple[Path, Path, Path]:
    """A one-tile X1Y1 fabric: pip lines `src,dst,feature`, BELs `(letter, type, inputs, outputs)`."""
    pips_path, bels_path, spec_path = (
        root / "pips.txt",
        root / "bel.v2.txt",
        root / "bitStreamSpec.csv",
    )
    pips_path.write_text(
        "#Tile-internal pips on tile X1Y1:\n"
        + "".join(
            f"X1Y1,{src},X1Y1,{dst},8,{feature}\n"
            for src, dst, feature in (p.split(",") for p in pips)
        )
    )
    bel_lines = []
    for letter, bel_type, inputs, outputs in bels:
        bel_lines.append(f"BelBegin,X1Y1,{letter},{bel_type},")
        bel_lines += [f"I,{pin},X1Y1.{pin}" for pin in inputs]
        bel_lines += [f"O,{pin},X1Y1.{pin}" for pin in outputs]
        bel_lines.append("BelEnd")
    bels_path.write_text("\n".join(bel_lines) + "\n")
    spec_path.write_text(
        "X1Y1\n"
        + "".join(
            f'{name},"{bits}"\n' if bits else f"{name},{{}}\n"
            for name, bits in features.items()
        )
    )
    return pips_path, bels_path, spec_path


def regfile_fabric(root: Path, mux_bit: int = 0, reg_bit: int = 10) -> Fabric:
    """A RegFile whose A_ADR0 mux selects its own AD0 at config 0, or GND0."""
    paths = write_fabric(
        root,
        ["AD0,A_ADR0,AD0.A_ADR0", "GND0,A_ADR0,GND0.A_ADR0"],
        [("A", "RegFile_32x4", ["A_ADR0"], ["AD0"])],
        {
            "AD0.A_ADR0": {mux_bit: "0"},
            "GND0.A_ADR0": {mux_bit: "1"},
            "A.AD_reg": {reg_bit: "1"},
            "A.BD_reg": {reg_bit + 1: "1"},
        },
    )
    return load_fabric(*paths)


def two_port_regfile_fabric(root: Path) -> Fabric:
    """A RegFile whose A_ADR0 and A_ADR1 muxes both select its AD0 at config 0: one loop, two cycles."""
    paths = write_fabric(
        root,
        [
            "AD0,A_ADR0,AD0.A_ADR0",
            "GND0,A_ADR0,GND0.A_ADR0",
            "AD0,A_ADR1,AD0.A_ADR1",
            "GND0,A_ADR1,GND0.A_ADR1",
        ],
        [("A", "RegFile_32x4", ["A_ADR0", "A_ADR1"], ["AD0"])],
        {
            "AD0.A_ADR0": {0: "0"},
            "GND0.A_ADR0": {0: "1"},
            "AD0.A_ADR1": {1: "0"},
            "GND0.A_ADR1": {1: "1"},
            "A.AD_reg": {10: "1"},
            "A.BD_reg": {11: "1"},
        },
    )
    return load_fabric(*paths)


def ground_ring_fabric(root: Path) -> Fabric:
    """A routing ring W0 -> W1 -> W0 whose W0 mux can select GND0."""
    paths = write_fabric(
        root,
        ["W1,W0,W1.W0", "GND0,W0,GND0.W0", "W0,W1,W0.W1"],
        [],
        {"W1.W0": {0: "0"}, "GND0.W0": {0: "1"}, "W0.W1": {}},
    )
    return load_fabric(*paths)


class LocalDesign:
    """Stands in for `eisenjoch.Context`: holds the BELs in `held`, ties a wire through its own GND0 pip."""

    def __init__(self, fabric: Fabric, held: frozenset[str] = frozenset()) -> None:
        self.fabric = fabric
        self.held = held
        self.fasm = ""

    def fasm_text(self) -> str:
        return self.fasm

    def configure_unused_bel(self, bel: str, *, features: list[str]) -> bool:
        if bel in self.held:
            return False
        tile, letter = bel.split("/")
        self.fasm += "".join(f"{tile}.{letter}.{feature}\n" for feature in features)
        return True

    def tie_off(self, net: str, *, wires: list[str]) -> str:
        for wire in wires:
            node = wire.replace("/", ".", 1)
            tile, name = node.split(".", 1)
            if any(i.source == f"{tile}.GND0" for i in self.fabric.muxes[node]):
                self.fasm += f"{tile}.GND0.{name}\n"
                return wire
        raise RuntimeError(f"Tie-off of {net}: no free chain reaches {wires}")


def lut_fabric(root: Path) -> Fabric:
    """An LC whose I0 mux selects its own O at config 0, or GND0."""
    paths = write_fabric(
        root,
        ["O,I0,O.I0", "GND0,I0,GND0.I0"],
        [("A", "FABULOUS_LC", ["I0", "I1", "I2", "I3", "Ci"], ["O", "Co"])],
        {
            "O.I0": {0: "0"},
            "GND0.I0": {0: "1"},
            **{f"A.{k}": v for k, v in LUT_INIT_BITS.items()},
        },
    )
    return load_fabric(*paths)


def test_blank_bitstream_closes_the_regfile_loop_through_the_default_mux(tmp_path):
    fabric = regfile_fabric(tmp_path)

    loops = find_loops(fabric, parse_fasm("", fabric).bits)

    assert [(loop.cycle, loop.bels) for loop in loops] == [
        (("X1Y1.A_ADR0", "X1Y1.AD0", "X1Y1.A_ADR0"), ("X1Y1.A:RegFile_32x4",))
    ]


@pytest.mark.parametrize("fasm", ["X1Y1.GND0.A_ADR0\n", "X1Y1.A.AD_reg\n"])
def test_selecting_a_constant_or_registering_the_read_port_opens_the_loop(
    tmp_path, fasm
):
    fabric = regfile_fabric(tmp_path)

    assert find_loops(fabric, parse_fasm(fasm, fabric).bits) == []


def test_unused_lut_holds_a_constant_and_closes_no_loop(tmp_path):
    fabric = lut_fabric(tmp_path)

    assert find_loops(fabric, parse_fasm("", fabric).bits) == []


def test_lut_that_depends_on_its_fed_back_input_closes_a_loop(tmp_path):
    fabric = lut_fabric(tmp_path)
    inverter = "X1Y1.A.INIT[15:0] = 16'b0101010101010101\n"

    loops = find_loops(fabric, parse_fasm(inverter, fabric).bits)

    assert [loop.cycle for loop in loops] == [("X1Y1.I0", "X1Y1.O", "X1Y1.I0")]


def test_reconfiguration_closes_a_loop_when_a_frame_unregisters_the_port_before_the_mux_moves(
    tmp_path,
):
    fabric = regfile_fabric(tmp_path, mux_bit=40, reg_bit=0)
    old = parse_fasm("X1Y1.A.AD_reg\n", fabric).bits
    new = parse_fasm("X1Y1.GND0.A_ADR0\n", fabric).bits

    found = transient_loops(fabric, old, new, frame_bits=32)

    assert [(step, loop.cycle) for step, loop in found] == [
        ((1, 0), ("X1Y1.A_ADR0", "X1Y1.AD0", "X1Y1.A_ADR0"))
    ]


def test_reconfiguration_that_moves_the_mux_first_passes_through_no_loop(tmp_path):
    fabric = regfile_fabric(tmp_path, mux_bit=0, reg_bit=40)
    old = parse_fasm("X1Y1.A.AD_reg\n", fabric).bits
    new = parse_fasm("X1Y1.GND0.A_ADR0\n", fabric).bits

    assert transient_loops(fabric, old, new, frame_bits=32) == []


def test_fasm_feature_missing_from_the_spec_is_rejected(tmp_path):
    fabric = regfile_fabric(tmp_path)

    with pytest.raises(ConfigLoopError, match="X1Y1.A.ACCout"):
        parse_fasm("X1Y1.A.ACCout\n", fabric)


def test_mux_without_an_all_zero_input_is_rejected(tmp_path):
    paths = write_fabric(
        tmp_path,
        ["AD0,A_ADR0,AD0.A_ADR0", "GND0,A_ADR0,GND0.A_ADR0"],
        [],
        {"AD0.A_ADR0": {0: "1", 1: "0"}, "GND0.A_ADR0": {0: "0", 1: "1"}},
    )

    with pytest.raises(ConfigLoopError, match="exactly one input"):
        load_fabric(*paths)


@pytest.mark.parametrize(
    ("fasm", "exit_code", "report"),
    [
        ("", 1, "1 loop(s) at rest"),
        ("X1Y1.A.AD_reg\nX1Y1.A.BD_reg\n", 0, "0 loop(s) at rest"),
    ],
)
def test_cli_exits_1_while_the_bitstream_closes_a_loop(
    tmp_path, fasm, exit_code, report
):
    regfile_fabric(tmp_path)
    (tmp_path / "design.fasm").write_text(fasm)
    args = [
        "--pips",
        tmp_path / "pips.txt",
        "--bels",
        tmp_path / "bel.v2.txt",
        "--spec",
        tmp_path / "bitStreamSpec.csv",
        "--fasm",
        tmp_path / "design.fasm",
    ]

    result = CliRunner().invoke(app, [str(arg) for arg in args])

    assert result.exit_code == exit_code, result.output
    assert report in result.stdout


@pytest.mark.parametrize(
    ("make_fabric", "held", "breaks"),
    [
        (regfile_fabric, frozenset(), LoopBreaks(registered=("X1Y1.A",), tied=())),
        (
            two_port_regfile_fabric,
            frozenset({"X1Y1/A"}),
            LoopBreaks(registered=(), tied=("X1Y1.A_ADR0", "X1Y1.A_ADR1")),
        ),
        (ground_ring_fabric, frozenset(), LoopBreaks(registered=(), tied=("X1Y1.W0",))),
    ],
)
def test_break_loops_registers_unused_bels_and_ties_the_remaining_cycles_to_ground(
    tmp_path, make_fabric, held, breaks
):
    fabric = make_fabric(tmp_path)
    design = LocalDesign(fabric, held)

    assert break_loops(design, fabric) == breaks
    assert find_loops(fabric, parse_fasm(design.fasm_text(), fabric).bits) == []


def test_break_loops_names_the_loop_no_ground_chain_reaches(tmp_path):
    paths = write_fabric(
        tmp_path,
        ["W1,W0,W1.W0", "W2,W0,W2.W0", "W0,W1,W0.W1"],
        [],
        {"W1.W0": {0: "0"}, "W2.W0": {0: "1"}, "W0.W1": {}},
    )
    fabric = load_fabric(*paths)

    with pytest.raises(ConfigLoopError, match="no free chain(.|\n)*routing ring"):
        break_loops(LocalDesign(fabric), fabric)
