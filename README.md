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
`git submodule update` and a Cargo git dependency on `himbaechel-db` skip it.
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
stage to run. The first supported device is the Himbächel `EXAMPLE` device.

## Import Verilog into CIRCT IR

The `circt-ir` crate holds a design in CIRCT's hw, comb and seq dialects. It
loads CIRCT at run time, so the workspace builds without it. Unpack the Linux
release and set `CIRCT_ROOT` to its directory:

```sh
mkdir -p build/circt
curl -L https://github.com/llvm/circt/releases/download/firtool-1.166.1/circt-full-shared-linux-x64.tar.gz |
  tar -xz -C build/circt --strip-components=1
export CIRCT_ROOT="$PWD/build/circt"
```

[sv-elab](https://github.com/povik/sv-elab) reads the Verilog and the crate
lowers its netlist to those dialects. Check out the `third_party/sv-elab`
submodule and build the bridge library. cmake fetches two dependencies of slang
from GitHub. Set `EISENJOCH_SV_ELAB` to the library:

```sh
git submodule update --init --checkout --recursive -- third_party/sv-elab
cmake -S crates/circt-ir/native -B build/sv-elab -DCMAKE_BUILD_TYPE=Release
cmake --build build/sv-elab --target eisenjoch-sv-elab
export EISENJOCH_SV_ELAB="$PWD/build/sv-elab/libeisenjoch-sv-elab.so"
```

The importer flattens the design, except for modules with a `keep_hierarchy`
attribute. A memory with initial contents, or one that a reset clears in whole,
becomes one register per word. A latch becomes an instance of
`eisenjoch_latch<width>`, and the exported Verilog defines that module.

The example imports a design and prints the Verilog that CIRCT exports. The
ignored tests do the same for the VTR designs in `benchmark/verilog`. They also
prove the arithmetic passes with `circt-lec`, which loads Z3 from `Z3_LIBRARY`.

```sh
cargo run -p circt-ir --example import -- "$CIRCT_ROOT" \
  --device=xc7a100t diffeq_paj_convert benchmark/verilog/diffeq1.v
Z3_LIBRARY=/path/to/libz3.so cargo test -p circt-ir -- --include-ignored
```

`opt` runs a pass pipeline on an MLIR file and prints the result. A pipeline
takes the passes that `opt --list-passes` prints and those of CIRCT. Some passes
choose by the resources of the device. `--chipdb=<file>` reads them from a
7-series chip database.

```sh
cargo run -p circt-ir --example opt -- "$CIRCT_ROOT" \
  --device=xc7a100t --passes=canonicalize,arith-combine design.mlir
```

## Map a design to a technology

A technology is a directory with a `technology.toml`, a Verilog file that declares
its cells and the map files that turn the generic cells of Yosys into them.
`crates/circt-ir/technologies` holds `xc7` and `fabulous`. A new technology needs
no change in Rust. The manifest has these entries:

| Entry | Content |
| --- | --- |
| `cells` | The Verilog file with the black boxes. Its attributes `clkbuf_sink`, `clkbuf_driver` and `iopad_external_pin` mark clock and pad pins. |
| `luts` | The `area` and the `delays` of a LUT with 1 input, 2 inputs and so on, up to 8. Each input has a delay in ps, the slowest input first. The delays include the net in front of the LUT. |
| `narrow_arithmetic` | The widest `sum` and `comparison` that `cover-luts` builds from LUTs, for two `variables` and for one operand `with_constant`. |
| `carry_chain` | `luts_per_bit`, the LUTs that a bit of a chain takes besides those of its operands. |
| `timing` | Optional. The delay of a `net` in ps, and for each of the `cells` the `source` of its numbers, `clock_to` outputs, `setup` of inputs and `paths` between them. A path has a delay for each bit of the output, and fewer delays belong to the highest bits. The net is added to each path, but not for an input in `dedicated`. |
| `maps.<name>` | The `files` and the `macros` of one `techmap` step. |
| `registers` | The register types of Yosys that the technology has, each with its legal initial values `0`, `1` or `01`. |
| `memories` | Optional. The `libraries` in the format of Yosys `memory_libmap` and the `conditions` that their `ifdef` blocks read. |
| `memories.costs` | The cost of logic in the unit of the libraries: a `register_bit`, a `mux_bit` of a 2:1 multiplexer, a decoded `write_select` and the `emulation` of a function that the cell lacks. |
| `multiplier` | Optional. The multiplier block of a DSP cell: its generic `cell`, the `width` of `a` and `b` and the `part` that one block of a wide product takes, the `signs` (`signed`, `alike` or `separate`) and the `minimum` operand and product width that is worth a block. |
| `multiplier.registers` | The `start` and `reset` value of its registers and the `stages` at `a`, `b`, `c`, `d`, `pre_sum`, `product` and `output`. Each register names its `enable` and `reset` pin, and registers with the same name share the pin. |
| `multiplier.pre_adder`, `multiplier.post_adder`, `multiplier.cascade` | Optional. The adder in front of the multiplier, the adder behind it with its `width`, and the `shifts` and the `length` of the cascade between blocks. |
| `pads.input`, `pads.output`, `clock_buffer` | Optional. The `cell` with its `input` and `output` ports. |

The passes `map-memories`, `map-multipliers`, `legalize-registers`, `cover-luts`,
`map-truth-tables`, `techmap{map=<name>}`, `insert-pads` and
`insert-clock-buffers` read it. This maps a design without memories and products
to 7-series cells and writes the JSON netlist of Yosys:

```sh
luts="hw.module(hw-aggregate-to-comb,convert-comb-to-synth),cse,canonicalize,cover-luts"
passes="canonicalize,cse,legalize-registers,techmap{map=registers},canonicalize,$luts"
passes="$passes,map-truth-tables,techmap{map=luts},insert-pads,insert-clock-buffers"
cargo run -p circt-ir --example import -- "$CIRCT_ROOT" --device=xc7a100t \
  --technology=crates/circt-ir/technologies/xc7 "--passes=$passes,canonicalize" \
  --output=json sha1 benchmark/verilog/sha.v > sha.json
```

`cover-luts` writes one truth table for each LUT and leaves a wider sum or
comparison as it is. It counts the delays of the mapped cells from `timing`, and a
cell without an entry has none. The delays of `fabulous` are the placeholders that
FABulous uses for a fabric without a timing model, so do not predict a clock
frequency with them.

A design with memories needs these steps before `legalize-registers`:

```sh
memories="remove-unused-state,map-memories,map-memories-to-registers,canonicalize,cse"
memories="$memories,techmap{map=memories},canonicalize,cse"
```

`map-memories` takes the cheapest cell of the libraries, absorbs the registers at
its ports and splits a memory that is too deep or too wide. It leaves a memory
that is cheaper in registers to `map-memories-to-registers`, which needs no
technology.

A design with products needs these steps after the memory steps and before
`legalize-registers`, because a legalised register no longer reaches the block:

```sh
multipliers="map-multipliers,remove-unused-state,canonicalize,cse"
multipliers="$multipliers,techmap{map=multipliers},canonicalize,cse"
```

`map-multipliers` splits a product that is too wide for one block. It packs the
registers, the adder in front and the sum behind a product into the block where
the function stays the same and the sum is on time. A product below the `minimum`
becomes logic.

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
net, and the target is 12 MHz without it. A design that fails timing after routing
exits 1 and gets no FASM unless `--timing-allow-fail` is passed. `eisenjoch` reads no PCF, so the IO
placement comes only from the `BEL` attributes in `top_wrapper.v`.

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
Upstream and `himbaechel-chipdb` must read the same BEL, wire and pip counts from
`npnr_baseline/shared_chipdb.bin`.

## Update the nextpnr revision

Fetch upstream and check out the new revision in the submodule. Run
`cargo test -p chipdb-layout`, which compares the `himbaechel-chipdb` structs
with upstream's `himbaechel/chipdb.h`. Rebuild the bridge and the upstream
executable, then run the tests above. Stage `third_party/nextpnr` to record the
new revision in Eisenjoch.
