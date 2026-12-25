"""Measure the clock skew table of a 7-series part with a local Vivado.

Every slice, block RAM and DSP site holds one register of a random chain on one
BUFG, so each site is launched from and captured at once per timing check.
"""

from __future__ import annotations

import csv
import json
import random
import re
import subprocess
from collections import defaultdict
from dataclasses import dataclass
from enum import StrEnum
from pathlib import Path
from typing import TYPE_CHECKING, Annotated

import typer
from loguru import logger

if TYPE_CHECKING:
    from collections.abc import Iterable, Sequence

PS_PER_NS = 1000
CHAIN_SEED = 1

SITES_TCL = """
create_project -in_memory -part {part}
set_property design_mode GateLvl [current_fileset]
link_design -part {part}
set out [open sites.csv w]
puts $out "site,kind,x,y,region"
foreach site [get_sites -filter {{{sites}}}] {{
  set tile [get_tiles -of $site]
  set x [get_property GRID_POINT_X $tile]
  set y [get_property GRID_POINT_Y $tile]
  puts $out "$site,[get_property SITE_TYPE $site],$x,$y,[get_clock_regions -of $site]"
}}
close $out
"""

PATHS_TCL = """
create_project -in_memory -part {part}
set_property design_mode GateLvl [current_fileset]
read_verilog chain.v
read_xdc chain.xdc
link_design -top chain -part {part}
set_property IS_ENABLED 0 [get_drc_checks {{NSTD-1 UCIO-1}}]
place_design
route_design -nets [get_nets clk]
set out [open paths.csv w]
puts $out "check,launch,capture,launch_ns,capture_ns,credit_ns"
foreach {{check corner other delay}} {{setup Slow Fast max hold Fast Slow min}} {{
  config_timing_corners -corner $corner -delay_type min_max
  config_timing_corners -corner $other -delay_type none
  set paths [get_timing_paths -from [get_clocks clk] -to [get_clocks clk] \\
    -delay_type $delay -max_paths {paths} -nworst 1]
  foreach path $paths {{
    set from [get_property STARTPOINT_PIN $path]
    set to [get_property ENDPOINT_PIN $path]
    set launch [get_property STARTPOINT_CLOCK_DELAY $path]
    set capture [get_property ENDPOINT_CLOCK_DELAY $path]
    puts $out "$check,$from,$to,$launch,$capture,[get_property CLOCK_PESSIMISM $path]"
  }}
}}
close $out
"""

STAGE = re.compile(r"s(\d+)/")


class SiteKind(StrEnum):
    """A site type with a clocked cell."""

    SLICEL = "SLICEL"
    SLICEM = "SLICEM"
    RAMB18E1 = "RAMB18E1"
    DSP48E1 = "DSP48E1"

    def cell(self, stage: int) -> str:
        """One register of the chain, from net `n[stage]` to net `n[stage + 1]`."""
        data, output = f"n[{stage}]", f"n[{stage + 1}]"
        match self:
            case SiteKind.SLICEL | SiteKind.SLICEM:
                return (
                    f"FDRE s{stage} (.C(clk), .CE(1'b1), .R(1'b0), "
                    f".D({data}), .Q({output}));"
                )
            case SiteKind.RAMB18E1:
                return (
                    f'RAMB18E1 #(.RAM_MODE("TDP"), .READ_WIDTH_A(1), '
                    f".WRITE_WIDTH_A(1)) s{stage} (.CLKARDCLK(clk), "
                    ".CLKBWRCLK(1'b0), .ENARDEN(1'b1), .ENBWREN(1'b0), "
                    ".REGCEAREGCE(1'b1), .REGCEB(1'b0), .RSTRAMARSTRAM(1'b0), "
                    ".RSTRAMB(1'b0), .RSTREGARSTREG(1'b0), .RSTREGB(1'b0), "
                    ".ADDRARDADDR(14'b0), .ADDRBWRADDR(14'b0), .WEA(2'b11), "
                    f".WEBWE(4'b0), .DIADI({{15'b0, {data}}}), .DIBDI(16'b0), "
                    f".DIPADIP(2'b0), .DIPBDIP(2'b0), .DOADO({output}));"
                )
            case SiteKind.DSP48E1:
                return (
                    f"DSP48E1 #(.AREG(1), .ACASCREG(1), .BREG(0), .BCASCREG(0), "
                    ".CREG(0), .DREG(0), .ADREG(0), .MREG(0), .PREG(1), "
                    ".ALUMODEREG(0), .CARRYINREG(0), .CARRYINSELREG(0), "
                    ".INMODEREG(0), .OPMODEREG(0), "
                    f'.USE_MULT("NONE")) s{stage} (.CLK(clk), .CEA1(1\'b0), '
                    ".CEA2(1'b1), .CEP(1'b1), .CEAD(1'b0), .CEALUMODE(1'b0), "
                    ".CEB1(1'b0), .CEB2(1'b0), .CEC(1'b0), .CECARRYIN(1'b0), "
                    ".CECTRL(1'b0), .CED(1'b0), .CEINMODE(1'b0), .CEM(1'b0), "
                    ".RSTA(1'b0), .RSTALLCARRYIN(1'b0), .RSTALUMODE(1'b0), "
                    ".RSTB(1'b0), .RSTC(1'b0), .RSTCTRL(1'b0), .RSTD(1'b0), "
                    ".RSTINMODE(1'b0), .RSTM(1'b0), .RSTP(1'b0), "
                    f".A({{29'b0, {data}}}), .B(18'b0), .C(48'b0), .D(25'b0), "
                    ".ACIN(30'b0), .BCIN(18'b0), .PCIN(48'b0), .ALUMODE(4'b0), "
                    ".CARRYCASCIN(1'b0), .CARRYIN(1'b0), .CARRYINSEL(3'b0), "
                    ".INMODE(5'b0), .MULTSIGNIN(1'b0), .OPMODE(7'b0000011), "
                    f".P({{p{stage}, {output}}}));"
                )


class Check(StrEnum):
    """A timing check, each timed in the corner where it is critical."""

    SETUP = "setup"
    HOLD = "hold"


@dataclass(frozen=True, slots=True, kw_only=True)
class Site:
    """A clocked site, with its tile in the prjxray grid."""

    name: str
    kind: SiteKind
    x: int
    y: int
    region: str

    @property
    def tile(self) -> tuple[int, int]:
        return self.x, self.y


@dataclass(frozen=True, slots=True, kw_only=True)
class ClockPath:
    """The clock delays and the pessimism credit of one register pair."""

    check: Check
    launch: Site
    capture: Site
    launch_ps: int
    capture_ps: int
    credit_ps: int


@dataclass(frozen=True, slots=True, kw_only=True)
class ClockDelays:
    """The clock delays of one tile, as launch and as capture of each check."""

    launch_setup_ps: int
    capture_setup_ps: int
    launch_hold_ps: int
    capture_hold_ps: int


def chain_netlist(sites: Sequence[Site]) -> str:
    """The register chain through `sites` in order, as structural Verilog."""
    cells = "\n".join(site.kind.cell(stage) for stage, site in enumerate(sites))
    unused = "\n".join(
        f"wire [46:0] p{stage};"
        for stage, site in enumerate(sites)
        if site.kind is SiteKind.DSP48E1
    )
    return f"""module chain(input clk_i, input d, output q);
wire clk_pad, clk;
(* DONT_TOUCH = "yes" *) wire [{len(sites)}:0] n;
{unused}
IBUF ibuf_clk (.I(clk_i), .O(clk_pad));
BUFG bufg (.I(clk_pad), .O(clk));
IBUF ibuf_d (.I(d), .O(n[0]));
OBUF obuf_q (.I(n[{len(sites)}]), .O(q));
{cells}
endmodule
"""


def chain_constraints(sites: Sequence[Site]) -> str:
    """The clock on the BUFG output and the site of every register."""
    clock = "create_clock -name clk -period 100 [get_pins bufg/O]"
    placed = (
        f"set_property LOC {site.name} [get_cells s{stage}]"
        for stage, site in enumerate(sites)
    )
    return "\n".join((clock, *placed)) + "\n"


def read_sites(report: Path) -> list[Site]:
    """The sites of a `SITES_TCL` report."""
    with report.open(newline="") as rows:
        return [
            Site(
                name=row["site"],
                kind=SiteKind(row["kind"]),
                x=int(row["x"]),
                y=int(row["y"]),
                region=row["region"],
            )
            for row in csv.DictReader(rows)
        ]


def read_paths(report: Path, sites: Sequence[Site]) -> list[ClockPath]:
    """The register to register paths of a `PATHS_TCL` report over `sites`."""

    def site_of(pin: str) -> Site:
        stage = STAGE.match(pin)
        if stage is None:
            raise ValueError(f"'{pin}' is not a pin of the register chain")
        return sites[int(stage[1])]

    def ps(ns: str) -> int:
        return round(float(ns) * PS_PER_NS)

    with report.open(newline="") as rows:
        return [
            ClockPath(
                check=Check(row["check"]),
                launch=site_of(row["launch"]),
                capture=site_of(row["capture"]),
                launch_ps=ps(row["launch_ns"]),
                capture_ps=ps(row["capture_ns"]),
                credit_ps=abs(ps(row["credit_ns"])),
            )
            for row in csv.DictReader(rows)
        ]


def tile_delays(paths: Iterable[ClockPath]) -> dict[tuple[int, int], ClockDelays]:
    """The delays of every tile, pessimistic over the sites it holds.

    Raises `ValueError` for a tile that no path launches from or captures at.
    """
    launches: dict[tuple[Check, tuple[int, int]], list[int]] = defaultdict(list)
    captures: dict[tuple[Check, tuple[int, int]], list[int]] = defaultdict(list)
    for path in paths:
        launches[path.check, path.launch.tile].append(path.launch_ps)
        captures[path.check, path.capture.tile].append(path.capture_ps)
    tiles = sorted({tile for _, tile in (*launches, *captures)})
    for tile in tiles:
        for check in Check:
            if not (launches[check, tile] and captures[check, tile]):
                raise ValueError(f"tile {tile} has no complete {check} measurement")
    return {
        tile: ClockDelays(
            launch_setup_ps=max(launches[Check.SETUP, tile]),
            capture_setup_ps=min(captures[Check.SETUP, tile]),
            launch_hold_ps=min(launches[Check.HOLD, tile]),
            capture_hold_ps=max(captures[Check.HOLD, tile]),
        )
        for tile in tiles
    }


def region_credits(paths: Iterable[ClockPath]) -> dict[tuple[Check, str, str], int]:
    """The least credit of every check, launch region and capture region."""
    seen: dict[tuple[Check, str, str], list[int]] = defaultdict(list)
    for path in paths:
        key = path.check, path.launch.region, path.capture.region
        seen[key].append(path.credit_ps)
    return {key: min(values) for key, values in sorted(seen.items())}


def skew_table(part: str, sites: Sequence[Site], paths: Sequence[ClockPath]) -> dict:
    """The table that `eisenjoch --clock-skew` reads.

    Raises `ValueError` when a region pair or a tile was not measured.
    """
    regions = sorted({site.region for site in sites})
    credit_ps = region_credits(paths)
    for launch in regions:
        for capture in regions:
            for check in Check:
                if (check, launch, capture) not in credit_ps:
                    raise ValueError(f"no {check} path from {launch} to {capture}")
    region_of = {site.tile: regions.index(site.region) for site in sites}
    return {
        "part": part,
        "clock_buffer": "BUFG_BUFG",
        "regions": regions,
        "credits_ps": {
            check.value: [[credit_ps[check, a, b] for b in regions] for a in regions]
            for check in Check
        },
        "tiles": [
            {
                "x": x,
                "y": y,
                "region": region_of[x, y],
                "launch_setup_ps": delays.launch_setup_ps,
                "capture_setup_ps": delays.capture_setup_ps,
                "launch_hold_ps": delays.launch_hold_ps,
                "capture_hold_ps": delays.capture_hold_ps,
            }
            for (x, y), delays in tile_delays(paths).items()
        ],
    }


def run_vivado(vivado: Path, script: str, *, work: Path, name: str) -> None:
    """Run `script` in `work`. Raises `CalledProcessError` when Vivado fails."""
    (work / f"{name}.tcl").write_text(script)
    command = [vivado, "-mode", "batch", "-nojournal", "-log", f"{name}.log"]
    logger.info("running Vivado for {}, log in {}", name, work / f"{name}.log")
    subprocess.run(
        [*command, "-source", f"{name}.tcl"],
        cwd=work,
        check=True,
        stdout=subprocess.DEVNULL,
    )


def main(
    output: Annotated[Path, typer.Option(help="Clock skew table to write")],
    work: Annotated[Path, typer.Option(help="Directory for the Vivado runs")],
    part: Annotated[str, typer.Option(help="Vivado part")] = "xc7a50tcsg324-1",
    vivado: Annotated[Path, typer.Option(help="Vivado executable")] = Path("vivado"),
) -> None:
    """Measure clock delays and pessimism credits, and write them as JSON."""
    work.mkdir(parents=True, exist_ok=True)
    kinds = " || ".join(f"SITE_TYPE == {kind}" for kind in SiteKind)
    run_vivado(
        vivado, SITES_TCL.format(part=part, sites=kinds), work=work, name="sites"
    )
    sites = read_sites(work / "sites.csv")
    random.Random(CHAIN_SEED).shuffle(sites)
    (work / "chain.v").write_text(chain_netlist(sites))
    (work / "chain.xdc").write_text(chain_constraints(sites))
    script = PATHS_TCL.format(part=part, paths=10 * len(sites))
    run_vivado(vivado, script, work=work, name="paths")
    paths = read_paths(work / "paths.csv", sites)
    output.write_text(json.dumps(skew_table(part, sites, paths)) + "\n")
    logger.info("wrote {} sites of {} to {}", len(sites), part, output)


if __name__ == "__main__":
    typer.run(main)
