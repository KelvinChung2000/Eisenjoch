<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/logo/logo-dark.svg">
    <img alt="Eisenjoch" src="docs/logo/logo-light.svg" width="400">
  </picture>
</h1>

Eisenjoch is an FPGA place-and-route tool for Himbächel chip databases. Run it
with the `eisenjoch` command, from Python with `eisenjoch.Context`, or from Rust
with `-p eisenjoch`.

The `nextpnr-upstream` crate runs upstream nextpnr packing, placement and routing
by loading a bridge library built from the pinned `third_party/nextpnr`
submodule. Its parity tests check the bridge against upstream's executable and
the `himbaechel-chipdb` reader against upstream's reader.

## Run opt_trans with native router2

Eisenjoch includes a native C++ router2 adapter for a Python-enabled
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
`git submodule update` and a Cargo git dependency on `eisenjoch-db` skip it.
`--checkout` overrides that setting.

```sh
cmake -S third_party/nextpnr -B build/nextpnr -DARCH=himbaechel \
  -DHIMBAECHEL_UARCH=example -DBUILD_PYTHON=OFF -DCMAKE_POSITION_INDEPENDENT_CODE=ON \
  -DCMAKE_PROJECT_INCLUDE="$PWD/crates/nextpnr-upstream/native/nextpnr.cmake"
cmake --build build/nextpnr --target eisenjoch-nextpnr
```

## Run upstream nextpnr from Rust

Load the bridge with `nextpnr_upstream::Nextpnr::load` and pass a `Request` to
`Nextpnr::run`. The request names the Himbächel device, the chip database, the
Yosys JSON input, the output path, the placer, the router, the seed and the last
stage to run. The first supported device is the Himbächel `EX1` device.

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

`--fasm` takes each FASM name from the chipdb. With `FAB_HIMBAECHEL__FASM_NAMES=true`, after
`gen_all_tile`, the plugin also writes these names to `fasm-names.json`. Add them to the chipdb:

```sh
uv run --project "$EISENJOCH" --extra cli eisenjoch-fasm-names \
  --chipdb my-project/.FABulous/chipdb-fabulous.bin \
  --names my-project/.FABulous/fasm-names.json --output chipdb-named.bin
```

Without the names, `eisenjoch --fasm` stops before placement.

With `--annotate-fasm`, the file also names the part, the site of each cell and the
net of each routed feature, as FASM annotations. The configured bits are the same.
Give `--part` when the chipdb serves several parts.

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
  --chipdb chipdb-named.bin --json design.json --fasm design.fasm
bit_gen -genBitstream design.fasm my-project/.FABulous/bitStreamSpec.bin design.bin
```

Timing-driven placement and routing is on by default and needs a net that
drives a register clock pin. Pass `--no-timing-driven` for a purely
combinational design. `--freq 50` sets a 50 MHz target on every register clock
net, and the target is 12 MHz without it. A design that fails timing after routing
exits 1 and gets no FASM unless `--timing-allow-fail` is passed. Here the IO
placement comes from the `BEL` attributes in `top_wrapper.v`. `--pcf design.pcf`
applies a FABulous physical constraints file before packing.

Timing is repaired before and after routing. Before routing, cells on failing
setup paths move, or their drivers are replicated. On 7-series parts, LUT1
buffers then go into paths that fail hold by more than 250 ps and have setup slack
to spare. Last, the critical connections get trial routes that share no wire, and
cells move while those routes gain setup slack. This step can take many minutes.

After nRoute resolves congestion, it reroutes connections that fail setup and
then adds wire delay to paths that fail hold. Hold has priority in that last step,
so it can use up setup slack.

`--sdc design.sdc` replaces `--freq` and reads times in ns. Queries match the
netlist's own cell, net and pin names. A FABulous `top_wrapper` has no ports, so
the clock source is the `Global_Clock` cell's `CLK` pin. IO delays go on the IO
cells' fabric-side pins, `O` for an input and `I` for an output.
The report counts the endpoints left unchecked, such as those without an IO delay.
They do not fail the timing check.

Clocks are ideal by default, so the report excludes clock skew.
`--clock-skew skew.json` adds the clock delays and pessimism credits of a table
to the timing repair, to routing and to the final timing check. The placer itself
uses ideal clocks. Hold is checked with fast delays only.

Measure the table of a 7-series part with a local Vivado.

```sh
uv run python -m chip_database.measure_clock_skew \
  --vivado /opt/Xilinx/2026.2/Vivado/bin/vivado --part xc7a50tcsg324-1 \
  --work build/skew --output skew.json
```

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

## Add FASM names to a chip database

`--fasm` needs a chip database with a FASM section, which holds the names of its
tiles, sites, pins and features. A generator creates every tile and pip, so it knows
these names. It gives them in one of two ways.

### Names file

A generator writes a JSON file beside its chip database, and `eisenjoch-fasm-names` adds it.
This suits a fabric with one site for each BEL and feature names that follow a rule. The
generator needs no eisenjoch package.

```json
{
  "version": 1,
  "chipdb_sha256": "the SHA-256 of the chip database",
  "known_ids": [],
  "parts": ["my-part"],
  "tile_name": "X{x}Y{y}",
  "site_name": "{tile}.{site}",
  "pip_feature": "{source}.{destination}",
  "tile_types": {
    "LOGIC": {
      "features": {"B.A": "7 !8", "C.A": "!7 8", "A.F": "", "A.INIT[0]": "3", "A.INIT[1]": "2"},
      "luts": {
        "A": [{
          "name": "LUT",
          "init": "A.INIT",
          "outputs": [{"name": "O", "inputs": ["I0"], "first_bit": 0}]
        }]
      }
    }
  }
}
```

A tile type lists each feature with its bits. `7` is a bit that the feature sets, and `!7` is
a bit that it clears. A PIP whose feature has no bits is permanent. Site pins, constants and
settings come from the chip database and the features.

### Python API

For any other device, the generator passes the names to `add_fasm_names` together with the
finished chip data:

```python
from pathlib import Path

from eisenjoch.chipdb import (
    Bit,
    FasmNames,
    Feature,
    Pip,
    PipKind,
    Tile,
    TileType,
    add_fasm_names,
)

switch = TileType(
    chip_type="SWITCH",
    pips={("IN", "OUT"): Pip(kind=PipKind.PROGRAMMABLE, feature="IN.OUT")},
    sites=[],
    features=[Feature(name="IN.OUT", bits=[Bit(number=0)])],
)
names = FasmNames(
    known_ids=[],  # the strings of constids.inc, if the generator has that file
    parts=["my-part"],
    tile_types={"SWITCH": switch},
    tiles={(0, 0): Tile(name="X0Y0", tile_type="SWITCH", sites=[])},
)
Path("chipdb.bin").write_bytes(add_fasm_names(chip_data, names=names))
```

Every pip of a tile type and every tile of the grid must have an entry. A pip inside a
site has no FASM name, so its entry is `None`.

The bits of a `Feature` tell which features exclude each other: two features of a tile that need
different values for one bit cannot both be on. The number of a `Bit` is any number that is unique
within the tile type. It is not a place in the bitstream, which the bitstream specification gives.

A `Site` lists its LUTs with the pins that each output reads, and its settings. A setting is
a number (`Word`) or a choice of options, where each option sets some features.
`site_settings(prefix, features)` makes the settings of a site from its features.

A name starts with a letter and has only letters, digits and `_`. The name of a site
or a setting can join such names with dots, and an option can be any text on one line.
`himbaechel_device::Device` rejects any other name, except on a wire that no named pip touches.
[`examples/add_fasm_names.py`](examples/add_fasm_names.py) names tiles with sites.
Rust programs call `with_fasm_names` of the crate
[`himbaechel-chipdb`](crates/himbaechel-chipdb).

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
cmake --build build/nextpnr --target nextpnr-himbaechel nextpnr-himbaechel-example-chipdb
NEXTPNR_BUILD="$PWD/build/nextpnr" cargo test -p nextpnr-upstream -- --ignored
```

These tests check two things. The bridge must route like `nextpnr-himbaechel`.
Upstream and `himbaechel-chipdb` must read the same BEL, wire and pip counts from
the example chip database, which nextpnr's own generator writes.

## Update the nextpnr revision

Dependabot looks at nextpnr `main` each day and opens a pull request for commits
that are at least 3 days old. CI runs the tests above on it. `cargo test -p
chipdb-layout` fails when upstream changes the chip database format. When upstream
changes its xilinx constids, copy them over
`crates/eisenjoch-db/src/chipdb/xilinx_constids.inc`.
