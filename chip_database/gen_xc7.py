"""Generate an XC7 chipdb of CLB, BRAM and DSP composite columns.

The standard variant has the resources of the device. The large variant has the paper's.
"""

import argparse
from dataclasses import dataclass
from pathlib import Path

from chip_database.gen_xc7_columns import (
    PAPER_TARGETS,
    ColumnPlan,
    Targets,
    discover_composites,
    solve_paper_scale,
    solve_standard_scale,
)
from chip_database.gen_xc7_hybrid import (
    CHIPDB_DIR,
    Fabric,
    generate_xc7_hybrid,
)
from chip_database.prjxray import load_tileconn, load_tilegrid
from chip_database.tile_parts import assemble
from chip_database.xc7_nodes import Grid
from chip_database.xc7_sites import site_pin_section


@dataclass(frozen=True)
class Variant:
    label: str
    padded_label: str


VARIANTS = {
    "standard": Variant("Standard composite", "Standard"),
    "large": Variant("Paper-scale", "Paper-scale"),
}


def _print_plan(plan: ColumnPlan, variant: Variant) -> None:
    height = plan.height
    print(
        f"{variant.label} solution: "
        f"H_CLB={height}, n_clb={plan.n_clb}, "
        f"H_BRAM={height}, n_bram={plan.n_bram}, "
        f"H_DSP={height}, n_dsp={plan.n_dsp}, "
        f"H_device={height}"
    )
    capacity = ", ".join(f"{count} {bel}" for bel, count in plan.capacity.items())
    print(f"{variant.label} capacity: {capacity}")
    print(f"{variant.padded_label} padded capacity: {capacity}")


def generate(
    output: Path,
    *,
    xray: Path,
    tilegrid: Path,
    tileconn: Path,
    variant: str,
    include_bufg: bool = True,
    targets: Targets | None = None,
) -> None:
    device = load_tilegrid(tilegrid)
    if variant == "large":
        plan = solve_paper_scale(targets or PAPER_TARGETS)
    else:
        plan = solve_standard_scale(device, targets)
    _print_plan(plan, VARIANTS[variant])
    fabric = Fabric(
        name=f"xc7_{variant}",
        device=f"XC7_{variant.upper()}",
        grid=plan.grid(),
        tileconn=load_tileconn(tileconn),
        composites=discover_composites(Grid.of(device), xray),
        include_bufg=include_bufg,
    )
    generate_xc7_hybrid(output, xray, fabric)


def main() -> None:
    parser = argparse.ArgumentParser(
        description="Generate XC7 standard or paper-scale chipdb"
    )
    parser.add_argument(
        "--variant",
        choices=tuple(VARIANTS),
        required=True,
        help="Database variant to generate",
    )
    parser.add_argument(
        "--xray", type=Path, required=True, help="Path to prjxray-db/artix7"
    )
    for name in ("tilegrid", "tileconn"):
        parser.add_argument(
            f"--{name}", type=Path, required=True, help=f"Path to device {name}.json"
        )
    parser.add_argument(
        "--output",
        type=Path,
        default=CHIPDB_DIR / "xc7_standard.bba",
        help="Output .bba path",
    )
    parser.add_argument(
        "--bin", action="store_true", help="Also assemble a .bin with bbasm"
    )
    parser.add_argument(
        "--no-bufg", action="store_true", help="Do not expose BUFG BELs"
    )
    parser.add_argument(
        "--targets",
        type=Targets.parse,
        help="Resource targets, e.g. lut=538000,ff=1075000,bram18=1728,dsp=768",
    )
    parser.add_argument("--size", help="Standard-variant grid override NxN")
    args = parser.parse_args()
    if args.size is not None and args.variant == "standard":
        raise ValueError("--size is not supported for the composite standard variant")

    generate(
        args.output,
        xray=args.xray,
        tilegrid=args.tilegrid,
        tileconn=args.tileconn,
        variant=args.variant,
        include_bufg=not args.no_bufg,
        targets=args.targets,
    )
    if args.bin:
        assemble(args.output, section=site_pin_section)


if __name__ == "__main__":
    main()
