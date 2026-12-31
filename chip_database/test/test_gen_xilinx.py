from dataclasses import dataclass
from typing import TYPE_CHECKING, Self, cast

import pytest
from himbaechel_dbgen.chip import Chip, TimingValue
from xilinx_gen import PipClass, PipExtraData

from chip_database.gen_xilinx import (
    MuxInput,
    SdfWire,
    SiteDelay,
    SliceDelays,
    mux_wires,
    set_site_constants,
    set_site_delays,
)

if TYPE_CHECKING:
    from xilinx_device import Tile

LUT = SiteDelay(fast_min=45, fast_max=56, slow_min=100, slow_max=124)
AMUX = SiteDelay(fast_min=71, fast_max=88, slow_min=168, slow_max=209)
UPSTREAM_STUB = 20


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
    slices = {"SLICEL": SliceDelays(lut=LUT, muxes={MuxInput("AOUTMUX", "O6"): AMUX})}

    set_site_delays(ch=ch, tt=tt, tile=cast("Tile", tile), slices=slices)

    (grade,) = ch.timing.speed_grades
    assert grade.pip_classes[pip.timing_idx].int_delay.slow_max == expected


@pytest.mark.parametrize(
    ("mux", "mux_input", "expected"),
    [
        ("AOUTMUX", "O6", SdfWire("a6lut", "amux")),
        ("BFFMUX", "BX", SdfWire("bx", "bff")),
        ("C5FFMUX", "IN_A", SdfWire("c5lut", "c5ff")),
        ("CEUSEDMUX", "IN", SdfWire("ce", "d5ff")),
    ],
)
def test_a_slice_mux_input_takes_the_delay_of_its_sdf_wires(
    mux: str, mux_input: str, expected: SdfWire
) -> None:
    assert expected in mux_wires(memory=False)[MuxInput(mux, mux_input)]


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
