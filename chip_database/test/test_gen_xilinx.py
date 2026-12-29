from dataclasses import dataclass
from typing import TYPE_CHECKING, Self, cast

import pytest
from himbaechel_dbgen.chip import Chip, ClockEdge, TimingValue
from xilinx_gen import PipClass, PipExtraData

from chip_database.gen_xilinx import (
    CONTROL_ARCS,
    LUT_PINS,
    SLICE_LETTERS,
    MuxInput,
    PinArc,
    RegisterCheck,
    RoutingArc,
    SiteDelay,
    SliceDelays,
    mux_arcs,
    set_cell_timings,
    set_site_constants,
    set_site_delays,
)

if TYPE_CHECKING:
    from pathlib import Path

    from xilinx_device import Tile

LUT = SiteDelay(fast_min=45, fast_max=56, slow_min=100, slow_max=124)
AMUX = SiteDelay(fast_min=71, fast_max=88, slow_min=168, slow_max=209)
UPSTREAM_STUB = 20
CHECK = RegisterCheck(setup_min=-57, setup_max=-45, hold_min=181, hold_max=241)


def slowest(slow_max: int) -> SiteDelay:
    return SiteDelay(fast_min=1, fast_max=2, slow_min=3, slow_max=slow_max)


def slice_delays(
    *,
    lut: SiteDelay = LUT,
    muxes: dict[MuxInput, SiteDelay] | None = None,
    lut5: int = 154,
    carry: int = 340,
    clock_to_q: int = 340,
    check: RegisterCheck = CHECK,
) -> SliceDelays:
    return SliceDelays(
        lut=lut,
        muxes=muxes or {},
        lut5={PinArc("A1", "O5"): slowest(lut5)},
        carry={PinArc("DI0", "CO0"): slowest(carry)},
        clock_to_q=slowest(clock_to_q),
        checks=dict.fromkeys(("D", "CE", "SR"), check),
    )


def sdf_cell(kind: str, instance: str, delays: str, checks: str = "") -> str:
    return (
        f'(CELL (CELLTYPE "{kind}") (INSTANCE {instance})'
        f" (DELAY (ABSOLUTE {delays})) (TIMINGCHECK {checks}))"
    )


def slice_sdf() -> str:
    """The cells of a SLICEL, with 0.02 ns for each mux input."""
    arcs: set[RoutingArc] = set(CONTROL_ARCS.values())
    for letter in SLICE_LETTERS:
        arcs |= set(mux_arcs(letter, has_shift_out=False).values())
    routing = [
        sdf_cell(
            "ROUTING_BEL",
            f"SLICEL/{instance}",
            " ".join(
                f"(INTERCONNECT {arc.source} {arc.sink} (0.005::0.01)(0.015::0.02))"
                for arc in sorted(arcs, key=lambda arc: arc.source)
                if arc.instance == instance
            ),
        )
        for instance in sorted({arc.instance for arc in arcs})
    ]
    lut6 = " ".join(f"(IOPATH {pin} O6 (0.045::0.056)(0.1::0.124))" for pin in LUT_PINS)
    cells = [
        sdf_cell("LUT6", "SLICEL", lut6),
        sdf_cell("LUT5", "SLICEL", "(IOPATH A1 O5 (0.05::0.06)(0.1::0.154))"),
        sdf_cell("CARRY4", "SLICEL", "(IOPATH CIN CO0 (0.05::0.06)(0.1::0.271))"),
        sdf_cell("CARRY4_O5", "SLICEL", "(IOPATH DI0 CO0 (0.05::0.06)(0.1::0.329))"),
    ]
    for index, letter in enumerate(SLICE_LETTERS):
        if index:
            path = f"(IOPATH DI{index} CO3 (0.05::0.06)(0.1::0.3))"
            cells.append(sdf_cell("CARRY4_O5", f"SLICEL/{letter}", path))
        output = "CO3" if index else "CO0"
        path = f"(IOPATH DI{index} {output} (0.07::0.09)(0.2::0.399))"
        cells.append(sdf_cell(f"CARRY4_{letter}X", "SLICEL", path))
    for flop, clock_to_q, recovery in (
        ("REG_INIT_FF", 0.340, 0.404),
        ("FF_INIT", 0.303, 0.358),
    ):
        cells.append(
            sdf_cell(
                flop,
                "SLICEL",
                f"(IOPATH CLK Q (0.099::0.124)(0.244::{clock_to_q}))",
                "(SETUP DIN (posedge CLK) (-0.057::-0.045))"
                "(HOLD DIN (posedge CLK) (0.181::0.241))"
                "(SETUP CE (posedge CLK) (0.088::0.109))"
                "(HOLD CE (posedge CLK) (-0.011::-0.009))",
            )
        )
        cells += [
            sdf_cell(
                f"{flop}_{level}",
                "SLICEL",
                "(IOPATH SR Q (0.1::0.2)(0.3::0.4))",
                f"(RECOVERY SR (posedge CLK) (0.288::{recovery}))"
                "(REMOVAL SR (posedge CLK) (-0.305::-0.248))",
            )
            for level in ("QH", "QL")
        ]
    header = '(SDFVERSION "3.0") (TIMESCALE 1ns)'
    return f"(DELAYFILE {header} {' '.join(routing + cells)})"


@pytest.fixture
def loaded(tmp_path: Path) -> SliceDelays:
    sdf = tmp_path / "slicel.sdf"
    sdf.write_text(slice_sdf())
    return SliceDelays.load(sdf)


@dataclass
class FakeWire:
    wire: str

    def name(self) -> str:
        return self.wire


@dataclass
class FakePin:
    wire: str
    low: float
    high: float

    def tile_wire(self) -> FakeWire:
        return FakeWire(self.wire)

    def min_delay(self) -> float:
        return self.low

    def max_delay(self) -> float:
        return self.high


@dataclass
class FakeSite:
    kind: str
    site_pins: list[FakePin]
    index: int = 0

    def site_type(self) -> str:
        return self.kind

    def available_variants(self) -> list[str]:
        return [self.kind]

    def variant(self, _name: str) -> Self:
        return self

    def pins(self) -> list[FakePin]:
        return self.site_pins


@dataclass
class FakeTile:
    site: FakeSite

    def sites(self) -> list[FakeSite]:
        return [self.site]


@pytest.mark.parametrize(
    ("site_type", "pip_class", "source", "mux", "mux_input", "expected"),
    [
        ("SLICEL", PipClass.SITE_ENTRANCE, "A1", "", "", 516),
        ("SLICEL", PipClass.LUT_PERMUTATION, "A1", "", "", 516),
        ("SLICEL", PipClass.LUT_ROUTETHRU, "A1", "", "", 516 + 124),
        ("SLICEL", PipClass.SITE_INTERNAL, "O6", "AOUTMUX", "O6", 209),
        ("SLICEL", PipClass.SITE_INTERNAL, "O6", "AFFMUX", "O6", UPSTREAM_STUB),
        ("SLICEL", PipClass.SITE_EXIT, "O6", "", "", UPSTREAM_STUB),
        ("RAMB18E1", PipClass.SITE_ENTRANCE, "A1", "", "", 516),
        ("RAMB18E1", PipClass.SITE_INTERNAL, "O6", "AOUTMUX", "O6", UPSTREAM_STUB),
    ],
)
def test_a_site_pip_takes_the_delay_of_its_pin_or_output_mux(
    site_type: str,
    pip_class: PipClass,
    source: str,
    mux: str,
    mux_input: str,
    expected: int,
) -> None:
    ch = Chip("xilinx", "test", 1, 1)
    ch.set_speed_grades(["DEFAULT"])
    ch.timing.set_pip_class("DEFAULT", "SITE_NULL", delay=TimingValue(UPSTREAM_STUB))
    tt = ch.create_tile_type("TILE")
    for wire in ("A1", "O6", "SINK"):
        tt.create_wire(wire)
    pip = tt.create_pip(source, "SINK", "SITE_NULL")
    pip.flags = pip_class.value
    pip.extra_data = PipExtraData(
        site_key=0, bel_name=ch.strs.id(mux), pip_config=ch.strs.id(mux_input).index
    )
    tile = FakeTile(FakeSite(site_type, [FakePin("A1", 0.4, 0.516)]))
    slices = {"SLICEL": slice_delays(muxes={MuxInput("AOUTMUX", "O6"): AMUX})}

    set_site_delays(ch=ch, tt=tt, tile=cast("Tile", tile), slices=slices)

    (grade,) = ch.timing.speed_grades
    assert grade.pip_classes[pip.timing_idx].int_delay.slow_max == expected


@pytest.mark.parametrize(
    ("wire", "expected"),
    [
        ("SLICE_X0Y0.CYINITGND_HARD0", "GND"),
        ("SLICE_X0Y0.CEUSEDVCC_HARD1", "VCC"),
        ("SLICE_X0Y0.CYINIT_OUT", ""),
    ],
)
def test_a_hard_wired_site_wire_carries_its_constant(wire: str, expected: str) -> None:
    ch = Chip("xilinx", "test", 1, 1)
    tt = ch.create_tile_type("TILE")
    tt.create_wire(wire)

    set_site_constants(ch=ch, tt=tt)

    assert tt.wires[0].const_value == ch.strs.id(expected)


@pytest.mark.parametrize(
    ("letter", "mux", "pin", "net", "sink"),
    [
        ("A", "AFFMUX", "AX", "ax", "aff"),
        ("B", "BFFMUX", "F8", "f8mux", "bff"),
        ("C", "COUTMUX", "F7", "f7bmux", "cmux"),
        ("D", "DFFMUX", "CY", "carry4_co3", "dff"),
        ("D", "DFFMUX", "MC31", "a6lut", "dff"),
        ("A", "A5FFMUX", "IN_A", "a5lut", "a5ff"),
        ("A", "A5FFMUX", "IN_B", "ax", "a5ff"),
    ],
)
def test_a_mux_input_takes_the_delay_of_the_net_it_selects(
    letter: str, mux: str, pin: str, net: str, sink: str
) -> None:
    arc = mux_arcs(letter, has_shift_out=True)[MuxInput(mux, pin)]
    assert (arc.source, arc.sink) == (net, sink)


@pytest.mark.parametrize(
    ("mux", "pin", "slow_max"),
    [
        ("AFFMUX", "AX", 20),
        ("CEUSEDMUX", "IN", 20),
        ("ACY0", "O5", 0),
        ("ACY0", "AX", 399 - 329),
        ("BCY0", "BX", 399 - 300),
    ],
)
def test_a_carry_input_is_slower_through_the_x_pin(
    loaded: SliceDelays, mux: str, pin: str, slow_max: int
) -> None:
    assert loaded.muxes[MuxInput(mux, pin)].slow_max == slow_max


def test_the_flip_flop_delays_hold_for_both_flip_flops_of_a_letter(
    loaded: SliceDelays,
) -> None:
    assert loaded.clock_to_q.slow_max == 340
    assert loaded.checks == {
        "D": CHECK,
        "CE": RegisterCheck(setup_min=88, setup_max=109, hold_min=-11, hold_max=-9),
        "SR": RegisterCheck(setup_min=288, setup_max=404, hold_min=-305, hold_max=-248),
    }


def test_the_cell_delays_hold_for_both_slice_types() -> None:
    ch = Chip("xilinx", "test", 1, 1)
    ch.set_speed_grades(["DEFAULT"])
    lut = ch.timing.add_cell_variant("DEFAULT", "SLICE_LUTX")
    lut.add_comb_arc("A1", "O6", TimingValue(100, 125))
    lut.add_comb_arc("A1", "O5", TimingValue(120, 150))
    lut.add_setup_hold(
        "CLK", "WE", ClockEdge.RISING, TimingValue(100), TimingValue(100)
    )
    ch.timing.add_cell_variant("DEFAULT", "SLICE_FFX")
    ch.timing.add_cell_variant("DEFAULT", "CARRY4")
    slower = RegisterCheck(setup_min=-74, setup_max=-40, hold_min=194, hold_max=262)

    set_cell_timings(
        ch.timing,
        {
            "SLICEL": slice_delays(carry=329, clock_to_q=340),
            "SLICEM": slice_delays(lut5=157, carry=327, clock_to_q=362, check=slower),
        },
    )

    (grade,) = ch.timing.speed_grades
    pins = {
        cell_type: next(
            cell.pin_data
            for cell in grade.cell_types
            if cell.type_variant == ch.strs.id(cell_type)
        )
        for cell_type in ("SLICE_LUTX", "SLICE_FFX", "CARRY4")
    }
    assert [arc.delay.slow_max for arc in pins["SLICE_LUTX"]["O6"].comb_arcs] == [
        124
    ] * 6
    assert [arc.delay.slow_max for arc in pins["SLICE_LUTX"]["O5"].comb_arcs] == [157]
    assert len(pins["SLICE_LUTX"]["WE"].reg_arcs) == 1
    assert [arc.delay.slow_max for arc in pins["CARRY4"]["CO0"].comb_arcs] == [329]
    (clock_out,) = pins["SLICE_FFX"]["Q"].reg_arcs
    assert clock_out.clk_q.slow_max == 362
    (data,) = pins["SLICE_FFX"]["D"].reg_arcs
    assert (data.setup.slow_max, data.hold.slow_max) == (-40, 262)
