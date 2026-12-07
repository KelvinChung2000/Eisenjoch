from pathlib import Path

import pytest
from eisenjoch.config_loops import (
    ConfigLoopError,
    Fabric,
    find_loops,
    load_fabric,
    parse_fasm,
    patch_loops,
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


def test_patch_registers_an_unused_regfile_and_leaves_no_loop(tmp_path):
    fabric = regfile_fabric(tmp_path)
    blank = parse_fasm("", fabric)

    patch = patch_loops(fabric, blank)

    assert patch.features == (("X1Y1", "A.AD_reg"), ("X1Y1", "A.BD_reg"))
    assert find_loops(fabric, parse_fasm(patch.fasm(), fabric).bits) == []


def test_patch_repoints_an_unused_mux_of_a_routing_ring_to_a_constant(tmp_path):
    paths = write_fabric(
        tmp_path,
        ["W1,W0,W1.W0", "VCC0,W0,VCC0.W0", "W0,W1,W0.W1"],
        [],
        {"W1.W0": {0: "0"}, "VCC0.W0": {0: "1"}, "W0.W1": {}},
    )
    fabric = load_fabric(*paths)
    blank = parse_fasm("", fabric)

    loops = find_loops(fabric, blank.bits)
    patch = patch_loops(fabric, blank)

    assert [loop.routing_only for loop in loops] == [True]
    assert patch.features == (("X1Y1", "VCC0.W0"),)


def test_patch_never_repoints_a_mux_to_a_wire_downstream_of_it(tmp_path):
    paths = write_fabric(
        tmp_path,
        ["W1,W0,W1.W0", "W2,W0,W2.W0", "W3,W0,W3.W0", "W0,W1,W0.W1", "W1,W2,W1.W2"],
        [],
        {
            "W1.W0": {0: "0", 1: "0"},
            "W2.W0": {0: "1", 1: "0"},
            "W3.W0": {0: "0", 1: "1"},
            "W0.W1": {},
            "W1.W2": {},
        },
    )
    fabric = load_fabric(*paths)
    blank = parse_fasm("", fabric)

    patch = patch_loops(fabric, blank)

    assert patch.features == (("X1Y1", "W3.W0"),)
    assert find_loops(fabric, parse_fasm(patch.fasm(), fabric).bits) == []


def test_patch_leaves_a_loop_the_design_closes_itself(tmp_path):
    fabric = regfile_fabric(tmp_path)
    design = parse_fasm("X1Y1.AD0.A_ADR0\n", fabric)

    patch = patch_loops(fabric, design)

    assert patch.features == ()
    assert [loop.cycle for loop in patch.unbroken] == [
        ("X1Y1.A_ADR0", "X1Y1.AD0", "X1Y1.A_ADR0")
    ]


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


def test_cli_fails_on_a_loop_and_passes_once_the_patch_is_written(tmp_path):
    regfile_fabric(tmp_path)
    files = [
        "--pips",
        tmp_path / "pips.txt",
        "--bels",
        tmp_path / "bel.v2.txt",
        "--spec",
        tmp_path / "bitStreamSpec.csv",
    ]
    runner = CliRunner()

    unpatched = runner.invoke(app, [str(arg) for arg in files])
    patched = runner.invoke(
        app, [str(arg) for arg in files] + ["--patch", str(tmp_path / "patch.fasm")]
    )

    assert unpatched.exit_code == 1, unpatched.output
    assert "1 loop(s) at rest" in unpatched.stdout
    assert patched.exit_code == 0, patched.output
    assert (tmp_path / "patch.fasm").read_text() == "X1Y1.A.AD_reg\nX1Y1.A.BD_reg\n"
