<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/logo/logo-dark.svg">
    <img alt="Eisenjoch" src="docs/logo/logo-light.svg" width="400">
  </picture>
</h1>

Use `nextpnr` to run upstream nextpnr packing, placement, and routing. It loads a
native nextpnr shared library in the Rust process. The first supported device is
the Himbächel `EXAMPLE` device.

Use `eisenjoch` for Eisenjoch's Rust algorithms. In Python, use
`eisenjoch.RustContext` for this flow. The existing `eisenjoch.Context` name also works.
In Cargo, select the Rust implementation with `-p eisenjoch`.

## Run opt_trans with native router2

The Rust flow includes a native C++ router2 adapter for a Python-enabled
`nextpnr-generic` executable. It exports the chipdb routing graph and fixed
placement and validates the returned routes against the original chipdb.

```sh
uv run --extra cli eisenjoch \
  --chipdb example.bin --json design.json --placer opt_trans \
  --router native-router2 --native-router2 /path/to/nextpnr-generic \
  --no-timing-driven --route-refine-passes 3
```

The optional refinement passes use modeled post-route delay on combinational
LUT6/IOB designs. They shorten net routes while preserving every sink's
connectivity and delay or improving it. Omit the refinement flag for other
designs. Use nRoute with clock constraints for timing-driven routing.

## Build upstream nextpnr

From the Eisenjoch repository root, check out the `third_party/nextpnr`
submodule at the revision recorded by Git. The bridge uses the Himbächel core
from upstream's CMake build. See [nextpnr build prerequisites](https://github.com/YosysHQ/nextpnr#prerequisites).

```sh
git submodule update --init --checkout --recursive -- third_party/nextpnr
```

`.gitmodules` sets `update = none` for this submodule, so a plain
`git submodule update` and a Cargo git dependency on `himbaechel-db` skip it.
`--checkout` overrides that setting.

```sh
cmake -S third_party/nextpnr -B build/nextpnr -DARCH=himbaechel \
  -DHIMBAECHEL_UARCH=example -DBUILD_PYTHON=OFF -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
  -DCMAKE_PROJECT_INCLUDE="$PWD/crates/nextpnr-upstream/native/nextpnr.cmake"
cmake --build build/nextpnr --target eisenjoch-nextpnr
```

## Run a design

Use a Yosys JSON netlist synthesized for the example device. Pass a chip database
for that device and a bridge library built from the revision above.

```sh
uv run --extra cli nextpnr --library build/nextpnr/libeisenjoch-nextpnr.so \
  --device EXAMPLE --chipdb crates/eisenjoch/tests/fixtures/npnr_baseline/shared_chipdb.bin \
  --json design.json --write routed.json --placer heap --router router2
```

Omit `--placer` and `--router` to use the upstream defaults. Use `--stop-after pack`
or `--stop-after place` to write an intermediate netlist. From Rust, call
`nextpnr_upstream::Nextpnr::load` and `Nextpnr::run`. The Python entry point is
`eisenjoch.run_upstream`.

## Place and route a FABulous project

`eisenjoch` reads a Himbächel chipdb that the FABulous `himbaechel_db` plugin
exports from the fabric model. The chipdb names the FABulous uarch, so
`eisenjoch` selects the FABulous packer without `--device`. The plugin lives in
`experimental_plugin/himbaechel_db` on the FABulous branch
`feat/himbaechel-db-export-plugin`. Stock FABulous cannot load it.

The exporter rejects a fabric whose tile X0Y0 is not `NULL`, since that tile
holds the global clock and constant driver BELs. It also rejects a fabric with
more than one user clock domain. The chipdb carries a fixed pip delay and
placeholder BEL delays, so Fmax that `eisenjoch` reports is not a silicon figure.

Check out that branch at `$FABULOUS` and install it with `uv sync`. Initialise
the nextpnr submodule there, which provides `himbaechel_dbgen`. Build `bbasm`
from the same submodule. FABulous loads the fabric through Yosys and
`synth_fabulous` reads the project's `yosys/` library, so Yosys must be on
`PATH`. The FABulous docs ask for 0.67 or later and this flow ran on 0.70.

```sh
git -C "$FABULOUS" submodule update --init experimental_plugin/himbaechel_db/_nextpnr
uv sync --directory "$FABULOUS"
cmake -S "$FABULOUS/experimental_plugin/himbaechel_db/_nextpnr/bba" -B build/bba
cmake --build build/bba
export PATH="$PWD/build/bba:$FABULOUS/.venv/bin:$PATH"
```

Export the chipdb from a project that has run `run_fab`. Rerun the export after
every fabric change, because the chipdb copies the fabric's tiles, BELs and pips.

```sh
FABulous -p my-project run --plugin "$FABULOUS/experimental_plugin/himbaechel_db" \
  "gen_routing_model --backend nextpnr-himbaechel"
```

The command writes `my-project/.FABulous/chipdb-fabulous.bin`. When FABulous
fails to load the fabric, for example with no Yosys on `PATH`, `FABulous run`
still exits 0 and writes nothing. Check that the log prints the chipdb path.

Synthesise with `synth_fabulous` and the project's `yosys/` library, as the
project's `Test/Taskfile.yml` `run-yosys` task does. The `BEL` attributes in
`top_wrapper.v` fix each IO cell to its BEL, and the FABulous packer keeps them.

```sh
cd my-project/user_design
yosys -p "read_verilog sequential_16bit_en.v; synth_fabulous -top top_wrapper \
  -json ../../design.json -extra-plib ../yosys/primitives/prims.v \
  -cells-map ../yosys/techmap/cells_map.v -arith-map ../yosys/techmap/arith_map.v \
  -extra-map ../yosys/techmap/ff_map.v -extra-map ../yosys/techmap/latches_map.v \
  -extra-map ../yosys/techmap/io_map.v -extra-mlibmap ../yosys/memlib/ram_regfile.txt \
  -extra-map ../yosys/techmap/regfile_map.v \
  -ff \$_DFF_P_ 0 -ff \$_DLATCH_?_ x -latches warn" top_wrapper.v
cd ../..
```

Place, route and write the bitstream with the project's `bitStreamSpec.bin`.
`$EISENJOCH` is this repository's checkout. The commands run from the directory
that holds `my-project`.

```sh
uv run --project "$EISENJOCH" --extra cli eisenjoch \
  --chipdb my-project/.FABulous/chipdb-fabulous.bin --json design.json --fasm design.fasm
bit_gen -genBitstream design.fasm my-project/.FABulous/bitStreamSpec.bin design.bin
```

Timing-driven placement and routing is on by default and needs a net that
drives a register clock pin. Pass `--no-timing-driven` for a purely
combinational design. `--freq 50` sets a 50 MHz target on every register clock
net, and the target is 12 MHz without it. `eisenjoch` reads no PCF, so the IO
placement comes only from the `BEL` attributes in `top_wrapper.v`.

`--sdc design.sdc` replaces `--freq` and reads times in ns. Queries match the
netlist's own cell, net and pin names. A FABulous `top_wrapper` has no ports, so
the clock source is the `Global_Clock` cell's `CLK` pin. IO delays go on the IO
cells' fabric-side pins, `O` for an input and `I` for an output.

```tcl
create_clock -name clk -period 20 [get_pins {clk_i/CLK}]
set_input_delay -clock clk -max 5 [get_pins {io*_i/O}]
set_input_delay -clock clk -min 1 [get_pins {io*_i/O}]
set_output_delay -clock clk -max 5 [get_pins {io*_i/I}]
set_output_delay -clock clk -min 1 [get_pins {io*_i/I}]
```

The IO cells are untimed black boxes, so each IO delay must include the IO BEL's
own pad-to-fabric delay. Inside a pattern, a `/` in a cell or net name is
written `\\/` and a `\` is written `\\\\`, as in `{u_core\\/q_reg/D}`.

Add `--break-config-loops`, which the next section explains, before the
bitstream goes onto silicon. FABulous 4dc66b20a, nextpnr 856ef0ff and Yosys 0.70
run this flow on the stock `sequential_16bit_en` demo.

## Check a FABulous bitstream for combinational loops

A FABulous config latch holds 0 unless the bitstream sets it. So every mux the
design leaves unused selects its all-zero input, and every unused BEL keeps
its default mode. On a fabric with a RegFile or MULADD, those defaults can
close combinational loops through blocks no design placed.
`eisenjoch-config-loops` reads the FABulous project's `pips.txt`, `bel.v2.txt`
and `bitStreamSpec.csv` and decodes the configuration a FASM file writes.
It reports every loop and exits 1 while one remains.

```sh
uv run --extra cli eisenjoch-config-loops \
  --pips my-project/.FABulous/pips.txt --bels my-project/.FABulous/bel.v2.txt \
  --spec my-project/.FABulous/bitStreamSpec.csv --fasm design.fasm
```

Omit `--fasm` to check a blank bitstream. `--from old.fasm` also checks each
state the latches pass through while `bit_gen` writes the new configuration over
`old.fasm`, column by column and frame by frame. The latches have no reset, so the
first configuration after power-up starts from undefined state and no FASM can
describe it.

To break the loops inside the flow, pass the `.FABulous` directory to `eisenjoch`.
After routing, `--break-config-loops` places a cell on each unused RegFile or MULADD
on a loop, which registers its read ports (`AD_reg`, `BD_reg`) or output (`ACCout`).
It then routes the GND net onto a free mux output of each cycle left. It fails when
no chain of free wires from a GND0 wire reaches a loop, which includes a loop the
design closes through its own nets.

```sh
uv run --extra cli eisenjoch --chipdb my-project/.FABulous/chipdb-fabulous.bin \
  --json design.json --fasm design.fasm --break-config-loops my-project/.FABulous
```

## Compare against the upstream executable

```sh
cmake --build build/nextpnr --target nextpnr-himbaechel
NEXTPNR_BUILD="$PWD/build/nextpnr" cargo test -p nextpnr-upstream -- --ignored
```

These tests check two things. The bridge must route like `nextpnr-himbaechel`.
Upstream and `himbaechel-db` must read the same BEL, wire and pip counts from
`npnr_baseline/shared_chipdb.bin`.

## Update the nextpnr revision

Fetch upstream and check out the new revision in the submodule. Run
`cargo test -p chipdb-layout`, which compares the `himbaechel-db` chipdb structs
with upstream's `himbaechel/chipdb.h`. Rebuild the bridge and the upstream
executable, then run the tests above. Stage `third_party/nextpnr` to record the
new revision in Eisenjoch.
