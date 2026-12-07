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
  --pips fabric/.FABulous/pips.txt --bels fabric/.FABulous/bel.v2.txt \
  --spec fabric/.FABulous/bitStreamSpec.csv --fasm design.fasm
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
uv run --extra cli eisenjoch --chipdb fabulous.bin --json design.json \
  --fasm design.fasm --break-config-loops fabric/.FABulous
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
