"""Demo: full Yosys -> Eisenjoch P&R flow on a blinky design."""

from pathlib import Path

from eisenjoch import Context, PlaceOptions, Placer, Router

ROOT = Path(__file__).resolve().parents[1]
CHIPDB = ROOT / "crates/eisenjoch/tests/fixtures/example.bin"
DESIGN = ROOT / "demo/blinky.json"
RULE = "=" * 60


def main() -> None:
    print(f"{RULE}\nEisenjoch demo: blinky on example arch\n{RULE}\n")

    ctx = Context(chipdb=str(CHIPDB))
    print(f"Chip: {ctx.width}x{ctx.height} grid")
    ctx.load_design(str(DESIGN))
    print(f"Design loaded: {len(ctx.cells)} cells, {len(ctx.nets)} nets\n")

    print("--- Packing ---")
    ctx.pack()
    print(f"After pack: {len(ctx.cells)} cells, {len(ctx.nets)} nets\n")

    print("--- Pre-placing clock IOB ---")
    lock_clock_to_its_pad(ctx)
    print("  $io$clk -> IO0 @ (1,0)\n")

    print("--- Placing (HeAP) ---")
    ctx.place(PlaceOptions(placer=Placer.HEAP, seed=42))
    print("Placement complete.\n")

    ctx.add_clock("clk", freq_mhz=100.0)
    print("--- Routing (nRoute) ---")
    ctx.route(router=Router.NROUTE)
    print("Routing complete.\n")

    print("--- Timing Report ---")
    print(f"{ctx.timing_report(stage='routed')}\n")
    print(f"{RULE}\nDEMO COMPLETE\n{RULE}")


def lock_clock_to_its_pad(ctx: Context) -> None:
    """Only the GCLK_OUT wire of tile (1, 0) reaches the clock ladder network."""
    ctx.place_cell("$io$clk", x=1, y=0, bel_name="IO0")


if __name__ == "__main__":
    main()
