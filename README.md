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
designs between `IOB` pads. They shorten net routes while preserving every sink's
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

## Synthesise Verilog

The `eisenjoch-synth` crate holds a design in CIRCT's hw, comb and seq dialects. It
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
cmake -S crates/eisenjoch-synth/native -B build/sv-elab -DCMAKE_BUILD_TYPE=Release
cmake --build build/sv-elab --target eisenjoch-sv-elab
export EISENJOCH_SV_ELAB="$PWD/build/sv-elab/libeisenjoch-sv-elab.so"
```

The importer flattens the design, except for modules with a `keep_hierarchy`
attribute. A memory that a reset clears in whole becomes one register per word.
A latch becomes an instance of `eisenjoch_latch<width>`, and the exported
Verilog defines that module. An instance of a black box keeps its attributes,
such as `BEL`, in the JSON netlist.

`eisenjoch synth` maps a design to a technology and writes the JSON netlist that
nextpnr reads. `--chipdb` takes the Himbächel `.bin` file of the device:

```sh
uv run eisenjoch synth benchmark/verilog/diffeq1.v --top diffeq_paj_convert \
  --technology technologies/xc7 --chipdb chipdb-xc7a100t.bin -o diffeq1.json
```

The suffix of `-o` chooses the form: `.json`, `.mlir` for the
[`pnr` dialect](#the-pnr-dialect-of-mlir) or `.v`. With `--word-level` it runs only the
passes before the mapping and writes a `.v` file. `--passes` takes a pipeline in the place of `MAPPING_PIPELINE`.

### Costs of a technology

The passes choose by what an operator costs in LUT sites, block RAMs, DSPs and delay.
`eisenjoch costs` maps each operator to the cells of the technology and writes what it
measures to `costs.json` in the technology:

```sh
uv run eisenjoch costs --technology technologies/xc7 --chipdb chipdb-xc7a100t.bin
```

The file holds the SHA-256 of the technology files and the cell kinds of the device.
`eisenjoch synth` stops when either differs, so run `eisenjoch costs` again after a change
to the technology. `technologies/xc7` ships its file. Each FABulous fabric has its own
cells, so `technologies/fabulous` ships none: pass `-o` to `costs` and `--costs` to `synth`.

### One command for each stage

`eisenjoch` without a stage packs, places and routes a netlist. Each stage is also a
subcommand and a command of its own:

| Stage | Command | Reads | Writes |
| --- | --- | --- | --- |
| `eisenjoch costs` | `eisenjoch-costs` | technology | cost file |
| `eisenjoch synth` | `eisenjoch-synth` | Verilog, cost file | mapped netlist |
| `eisenjoch place` | `eisenjoch-place` | mapped netlist | placed netlist |
| `eisenjoch route` | `eisenjoch-route` | placed netlist | routed netlist, FASM, SDF, report |

This takes a design for a FABulous fabric from Verilog to FASM. `pads.v` declares the
`Global_Clock` and IO cells of the project as black boxes, and `top.v` holds one for each pad:

```sh
uv run eisenjoch costs --technology technologies/fabulous --chipdb chipdb-named.bin -o costs.json
uv run eisenjoch synth top.v pads.v --top top --technology technologies/fabulous \
  --chipdb chipdb-named.bin --costs costs.json -o mapped.json
uv run eisenjoch place mapped.json --chipdb chipdb-named.bin -o placed.json
uv run eisenjoch route placed.json --chipdb chipdb-named.bin --fasm design.fasm
```

The placement is that of the whole flow. The routes can differ, because the router takes
the nets in the order of the file.

A 7-series design takes the same three stages. `--package` names the package of the part, and
the pads without a `BEL` attribute go to its bonded pads. `--device` is not necessary.
The chip database needs a [device section](#device-section).

```sh
uv run eisenjoch synth top.v --top top --technology technologies/xc7 \
  --chipdb chipdb-xc7a100t.bin -o mapped.json
uv run eisenjoch place mapped.json --chipdb chipdb-xc7a100t.bin --package fgg676 \
  --freq 100 -o placed.json
uv run eisenjoch route placed.json --chipdb chipdb-xc7a100t.bin -o routed.json
```

`eisenjoch synth` writes the BELs of the technology, see
[Map the cells to BELs](#map-the-cells-to-bels). `nextpnr-himbaechel` and the simulation
models need the library cells, which `eisenjoch synth --library-cells` writes.

### The `pnr` dialect of MLIR

A netlist between two stages is nextpnr JSON or, with the suffix `.mlir`, the `pnr` dialect of
MLIR. The dialect has ops for the cells, the nets, the placement, the clusters, the clocks and
the routes. `eisenjoch` reads and writes it without an MLIR library:

```sh
uv run eisenjoch place mapped.mlir --chipdb chipdb-named.bin -o placed.mlir
```

`crates/eisenjoch-db/src/dialect/pnr.irdl.mlir` defines the dialect. With that file, the
`mlir-opt` of a CIRCT release checks a netlist, runs passes on it and prints it. `eisenjoch`
reads what it prints. It does not read MLIR bytecode, which `mlir-opt` converts to text:

```sh
"$CIRCT_ROOT/bin/mlir-opt" --irdl-file=crates/eisenjoch-db/src/dialect/pnr.irdl.mlir placed.mlir
```

### Work on the passes

The ignored tests need the two variables above. They also prove the arithmetic passes
with `circt-lec`, which loads Z3 from `Z3_LIBRARY`:

```sh
Z3_LIBRARY=/path/to/libz3.so cargo test -p eisenjoch-synth -- --include-ignored
```

`opt` runs a pass pipeline on an MLIR file and prints the result. A pipeline
takes the passes that `opt --list-passes` prints and those of CIRCT. Some passes
choose by the costs of the technology and the resources of the device.

```sh
cargo run -p eisenjoch-synth --example opt -- "$CIRCT_ROOT" \
  --chipdb=chipdb-xc7a100t.bin --technology=technologies/xc7 \
  --passes=canonicalize,arith-combine design.mlir
```

## Map a design to a technology

A technology is a directory with a `technology.toml`, a Verilog file that declares its
cells, an SDF file with their delays, and a function file and a map file for each generic
cell that the passes can use. `technologies` holds `xc7` and `fabulous`,
and files in `common` that several technologies name. A new technology needs no change in
Rust.
`crates/eisenjoch-synth/tests/technologies/one-of-each` is a small one to start from, with a
LUT, a flip-flop, a carry chain, a multiplier and a block RAM. To add one:

1. Declare the cells as black boxes with their [attributes](#attributes-of-the-cells). Take
   the names of the BELs and their pins from the chip databases of the devices.
2. Write the map file of the LUTs. Then describe a cell that adds and a flip-flop, as in
   [Describe a cell](#describe-a-cell). The other cells are optional. Without a cell that
   multiplies, products become logic. A design with a memory needs a memory cell.
   List the files that [build sums and comparisons](#build-sums-and-comparisons) from the
   cell that adds.
3. Write the [delays](#delays-of-the-cells) of every cell that the map files instantiate. A
   placeholder is allowed when the comment above the cell says so.
4. List the files in the manifest, and the shapes that the device has.

The passes need to know what a sum, a selection, a product, a memory or the logic around
a memory cell costs. No entry states that. Each run maps small operators to the cells of
the technology and measures their area and delay. A cell in them that has no delays in
the SDF file is an error.

The manifest lists files and shapes, and says nothing about a device. `Technology::device`
reads these numbers from a chip database: the LUT sites, the part of them that can hold a
memory, the BELs of the cells that multiply or have a memory and the longest chain of each
cell.

The mapping does not use a cell or a shape whose BEL the device lacks. Without the cells
that multiply, products become logic. Memories go to the other memory cells or to
registers. A sum that is too wide for LUTs needs the cell that adds, so a device without it
is an error. The database cannot tell an absent BEL from a wrong name in the cell file, so
each run of a pipeline gives a warning for each cell that needs a BEL which the device
lacks.

The manifest has these entries:

| Entry | Content |
| --- | --- |
| `black_boxes` | The cell file, which is the Verilog file with the black boxes. See [Attributes of the cells](#attributes-of-the-cells). |
| `timing` | The SDF file with the [delays of the cells](#delays-of-the-cells). |
| `cells.<name>` | A generic cell that the passes can use, see [Describe a cell](#describe-a-cell). The cell `lut` is required. |
| `constructions.<name>` | An operator that the technology builds from cells: its `function` file and its `maps`. See [Build sums and comparisons](#build-sums-and-comparisons). |
| `construction_helpers` | Files with modules that these map files share, such as the carry chain. |
| `maps.<name>` | Optional. The `files` and the `defines` of a `techmap` step of your own, which `techmap{map=<name>}` runs. `black_boxes` names a file with the cells that only this map uses. The map `bels` is the last step of `eisenjoch synth`, see [Map the cells to BELs](#map-the-cells-to-bels). |

This maps a design to 7-series cells and writes the JSON netlist of Yosys:

```sh
uv run eisenjoch synth benchmark/verilog/sha.v --top sha1 \
  --technology technologies/xc7 --chipdb chipdb-xc7a100t.bin -o sha.json
```

`map-memories` takes the cheapest memory cell, absorbs the registers at
its ports and splits a memory that is too deep or too wide. It leaves a memory
that is cheaper in registers to `map-memories-to-registers`, which needs no
technology.

A memory with initial contents goes only to cells that take them, or to registers.
One that nothing writes can also become LUTs.

`allocate-dsps` chooses for the whole design which products use DSPs. It runs after the
memories are mapped, so it knows the LUT sites and the blocks that they take. A design that
fits comes first, then a short slowest path, and then a balance between LUT sites and DSPs.
A design that does not fit gives a warning with the LUT sites that it needs and the blocks
that it takes. With `--word-level` no memory is mapped, and an estimate takes its place.

`map-cells` fits products into the described cells that multiply. It splits a
product that is too wide for one cell, and takes the cells and shapes that need the
least area together with the LUTs that add up the parts. It takes in the registers, the adder in front
and the sum behind a product where the function stays the same and the sum is on
time. A product with an operand of 1 bit or a result of fewer than 9 bits becomes logic.

`map-shift-registers` takes rows of register bits that load at the same time and
have no reset. It cuts a row behind a stage that something else reads, unless the
only other reader is a selection of one stage and a cell has a variable tap. It
cuts a long row into several described cells. A row stays in flip-flops where they
take no more area than the cells.

`map-constructions` builds the sums, differences and order comparisons that are too wide
for LUTs. Each one becomes an operator, and the pass takes the cheapest of the map files that
the technology has for it. A difference and the comparisons of the same operands share one
operator. See [Build sums and comparisons](#build-sums-and-comparisons).

`legalize-registers` fits each register bit into a described flip-flop or latch. Where no
cell has the enable, the reset, the start value or the clock edge that the bit needs, it
builds that from logic around the cell. A bit that no logic can help, such as one with an
asynchronous reset that no cell has, is an error.

`cover-luts` writes one truth table for each LUT. It takes in a sum of up to 3 bits and
a comparison of up to 8 bits, or of up to 6 and 64 bits where one operand is a constant.
It leaves a wider one as it is. It counts the delays of the mapped cells from the SDF
file, and a cell that only the design uses and that the file lacks has none. The delays
of `fabulous` are the placeholders that FABulous uses for a fabric without a timing
model, so do not predict a clock frequency with them.

`map-truth-tables` writes a `$lut` for each truth table. `insert-pads` puts an `$input_pad`
or an `$output_pad` at each bit of the ports of the top module, and `insert-clock-buffers`
puts a `$clock_buffer` in front of the clock pins. A bit that has a pad or a buffer gets no
other. The last `techmap{map=cells}` turns these cells into real ones.

### Build sums and comparisons

The pass asks for `$add` and `$sum`, and their map files also use `$carry`. The function
files are in `technologies/common/constructions`:

| Operator | Function |
| --- | --- |
| `$add` | `A + B + CI`, with the carry out `CO` and the carry of signed words `SIGNED_CO`. A comparison is a carry out. |
| `$carry` | The carry out alone. |
| `$sum` | The sum of the words in `T`. A bit in `NEGATIVE` marks a word to subtract. |

`[constructions.<name>]` lists one or more map files for each. To add a way to build an
operator, write a map file with a module of the same name and add it to `maps`. Its ports and
parameters are those of the function file. A file that leaves out an output is not a
candidate where the design reads that output. Inputs with the attribute `symmetric` in the
function file can swap their bits at each place, so the pass puts a constant bit into the
first of them.

```verilog
module \$carry #(parameter WIDTH = 1, CHAIN_adder = 1) (
	input [WIDTH-1:0] A, B,
	input CI,
	output CO
);
	wire _TECHMAP_FAIL_ = CHAIN_adder == 0;
	generate if (CHAIN_adder > 0) \$carry_chain #(.WIDTH(WIDTH), .CELLS(CHAIN_adder)) chain (
		.A(A), .B(B), .CI(CI), .Y(), .CO(CO)
	); endgenerate
endmodule
```

A file refuses an operator with `_TECHMAP_FAIL_`. It can instantiate described cells with a
chain, the operators and the modules of `construction_helpers`. An operator that leads back
to the same one is an error. The pass sets these parameters where a map file declares them:

| Parameter | Value |
| --- | --- |
| `NETS_<input>` | 16 bits for each bit of the input. Equal numbers are the same net. Numbers that differ in the lowest bit alone are complements. 0 and 1 are the constants. |
| `NEEDS_<output>` | Whether the design reads the output. |
| `LUT_INPUTS` | The inputs of the largest LUT that costs no more for each input than a smaller one. |
| `CHAIN_<cell>` | The cells in the longest chain of the device, or 0 if the device lacks the BEL. |

The pass maps each candidate to cells and LUTs and compares the areas, then the delays. It
does not check that a map file computes the function, so test a new one with a simulation.

### Attributes of the cells

The physical facts of a cell are attributes in the cell file:

| Attribute | On | Content |
| --- | --- | --- |
| `area` | Cell | The LUT sites that nothing else can use, in the unit of the LUT areas. A cell without it takes none, such as a carry chain beside the LUTs or a block with a site of its own. |
| `bel` | Cell | The type of BEL that holds the cell. A cell that multiplies needs it, and so does a cell with a chain. |
| `bels` | Cell | The number of these BELs, 1 by default. |
| `net_delay` | Cell | The delay in ps of a net of general wires. Give it to the largest cell that makes a LUT alone, and to no other. Its `bel` and `bels` are the BELs that hold the LUTs of the device. |
| `cover_net_delay` | Cell | The delay in ps of a routed net, for the cover of the logic with LUTs. `net_delay` then counts only in the choice between DSPs, carry chains and LUTs for an operator. Without this attribute, `net_delay` counts in both. |
| `cover_delay` | Cell | The delay in ps of each path through a LUT cell in the cover of the logic, in place of its delays in the SDF file. Give it to LUTs whose pins the router can swap. |
| `lut_pin` | Cell | The pin of the chip database that only the LUT BELs which can hold the cell have. Give it to a LUT RAM and a shift register, where not every LUT has a memory. All cells that have it name the same pin. |
| `chain_out`, `chain_in` | Port | The pin of the BEL that wires connect to the next cell of a chain, or to the one before. The longest chain that the PIPs and nodes between these pins make limits the chains. |
| `dedicated` | Port | Marks an input that dedicated wires reach, such as a carry input. Its net has no delay. It has no value. |
| `lut_inputs` | Port | In the cover of the logic, each pin of the input takes a LUT of its own with up to this number of inputs, such as the select input of a carry chain. No net lies between that LUT and the pin. The device adds a LUT where the cover has only a wire. |
| `clkbuf_sink`, `clkbuf_driver`, `iopad_external_pin` | Port | Marks a clock pin or a pad pin, as in Yosys. |

An attribute that is not in the table is an error, except `blackbox`. The name of a pin or a
BEL stands in quotation marks:

```verilog
(* blackbox, area = 1, cover_delay = 124, bel = "SLICE_LUTX", bels = 2, net_delay = 300,
   cover_net_delay = 950 *)
module LUT6 #(parameter [63:0] INIT = 0) (output O, input I0, I1, I2, I3, I4, I5);
endmodule

(* blackbox, area = 4, lut_pin = "WE" *)
module RAM32M (output [1:0] DOA, input [4:0] ADDRA, input [1:0] DIA, input WCLK, WE);
endmodule

(* blackbox, bel = "RAMB18E1_RAMB18E1", bels = 2 *)
module RAMB36E1 (input CLKARDCLK, input [15:0] ADDRARDADDR, output [31:0] DOADO);
endmodule

(* blackbox, bel = "CARRY4" *)
module CARRY4 (
	(* chain_out = "CO3" *) output [3:0] CO,
	output [3:0] O,
	(* chain_in = "CIN", dedicated *) input CI,
	input CYINIT,
	input [3:0] DI,
	(* lut_inputs = 4 *) input [3:0] S
);
endmodule
```

### Delays of the cells

The SDF file has a `CELL` for each black box, with `(INSTANCE *)`, because the delays count
for all instances. State the source of the numbers in a comment above the cell.

```
(DELAYFILE
  (TIMESCALE 1ps)
  // The data sheet of the device
  (CELL
    (CELLTYPE "MULTIPLIER")
    (INSTANCE *)
    (DELAY (ABSOLUTE
      (COND PREG == 0 && (AREG == 1 || AREG == 2) (IOPATH (posedge CLK) P (2952)))
      (COND PREG == 0 && AREG == 0 (IOPATH A[0] P[1] (2823)))))
    (TIMINGCHECK
      (SETUP (COND PREG == 1 A) (posedge CLK) (254)))))
```

| Entry | Meaning |
| --- | --- |
| `IOPATH` from an edge | The time from the clock edge to an output. A path from an asynchronous reset has no edge. |
| Other `IOPATH` | The delay from an input to an output, without the net in front of the input. The `net_delay` or `cover_net_delay` of the LUT cell comes on top, unless the input is `dedicated`. In the cover, an input with `lut_inputs` has no net either. |
| `SETUP` | The time that an input needs before the clock edge. It counts for all bits of a port. |

A pin is a port, which stands for all its bits, or one bit such as `S[0]`. Each entry has
one delay, which is a whole number of ps. The longest delay counts where a pin has several.
`TIMESCALE` is required.

`COND` compares parameters of the cell with integers or words by `==`, and combines that
with `&&`, `||` and parentheses. Every other entry or condition is an error.

### Describe a cell

Each generic cell has an entry `cells.<name>` in the manifest and two files. The function
file holds a module `$<name>` that states in behavioural Verilog what the cell does, with
its registers inside. The map file holds a module with the same name that instantiates
cells of the cell file, and `techmap{map=cells}` applies it. No entry states the kind of a
cell. A module with an array of words is a memory cell, and any other one computes.

The entry has these keys:

| Key | Content |
| --- | --- |
| `function`, `map` | The two files. A path is relative to the manifest, and several technologies can name one file. |
| `shapes` | Optional. The forms that the device has. Each one gives values to the parameters that change a width or a depth. A cell without such a parameter has no `shapes`. |
| `defines` | Optional. The Verilog macros for both files. |

A shape takes the area, the BELs and the `lut_pin` of the cells that its map file
instantiates, while the options of the cell have their default values. Logic that the map
file adds has no area. A map file without a cell of the cell file is an error.

The attributes `chain_in` and `chain_out` on an input and an output of the function file say
that wires connect them between neighbours. They have no value there. The map file connects
both ports to pins with the same attributes on one cell of the cell file.

A block costs its share of the LUT sites of the device. With 63400 sites and 270 block
RAMs, one of them costs as much as 235 sites.

The LUT sites with the `lut_pin` limit the cells that need it, and do not change their
cost. The BELs of the cells that multiply or have a memory are the blocks, and the device
limits them too. The memories take theirs
first. The first of them are those that only blocks can hold, and then those with the
most bits. The products take the blocks that are left, and the shift registers take the
LUT sites with the `lut_pin` that are left. When a resource runs out, a memory moves to
the cheapest other cell that fits or to registers, and a shift register stays in flip-
flops. A memory that has no other place is an error.

```toml
[cells.mul_12x9]
function = "cells/mul_12x9.v"
map = "cells/mul_12x9_map.v"

[cells.lut_ram]
function = "cells/lut_ram.v"
map = "cells/lut_ram_map.v"
shapes = [{ ADDRESS = 5, WIDTH = 8 }, { ADDRESS = 6, WIDTH = 1 }]

[cells.flip_flop]
function = "../common/flip_flop.v"
map = "../common/flip_flop_map.v"
defines = { FLIP_FLOP = "DFF" }
```

The two headers decide what each port and parameter is:

| Description | Map file | Meaning |
| --- | --- | --- |
| Input | Input | A pin of the cell. |
| Input | Parameter | An option. It may only select or invert a clock, and the pass picks its value. |
| Parameter | Parameter | The start value of registers, or a shape that the manifest lists. |

A register without a start value in the description fits only bits whose start value the
design leaves open.

#### The cells that passes write by name

The passes write four cells with a fixed interface. The files in `common` state their
function, so a technology only needs the map files:

| Cell | Function file | Interface |
| --- | --- | --- |
| `lut` | `common/lut.v` | The parameters `WIDTH` and `LUT`, the truth table, the input `A` with `WIDTH` bits and the output `Y`. |
| `input_pad`, `output_pad` | `common/input_pad.v`, `common/output_pad.v` | The input `I` and the output `O`. A technology has both or none. |
| `clock_buffer` | `common/clock_buffer.v` | The input `I` and the output `O`. Optional. |

The LUT has the shapes `WIDTH = 1`, `WIDTH = 2` and so on, up to at most 8. The passes read
the area and the delays of each size from the cells that the map file instantiates for it. The
map file connects only cells of the cell file and `$lut` cells with fewer inputs, and the
slowest pin to `A[0]`.

```toml
[cells.lut]
function = "../common/lut.v"
map = "lut_map.v"
shapes = [{ WIDTH = 1 }, { WIDTH = 2 }, { WIDTH = 3 }, { WIDTH = 4 }]
```

#### A cell that computes

This cell multiplies and can hold the product in a register:

```verilog
module \$mul_12x9 (
	input OUTPUT_REGS,
	input CLK, EN_OUT,
	input signed [11:0] A,
	input signed [8:0] B,
	output signed [20:0] Y
);
	wire signed [20:0] product = A * B;
	reg signed [20:0] held = 0;
	always @(posedge CLK)
		if (EN_OUT) held <= product;
	assign Y = OUTPUT_REGS ? held : product;
endmodule
```

A description consists of registers, latches, `+`, `-`, `*` and `?:`. The clock, the enable and
the reset of a register are bits of ports.

#### A memory cell

The module holds one array of words, and the pass finds the ports, the enables, the resets and the options in it:

```verilog
module \$ram_256x16 (
	input [15:0] UNKNOWN,
	input WRITE_FIRST,
	input CLK, EN, RST,
	input [1:0] WE,
	input [7:0] ADDR,
	input [15:0] WD, RESET,
	output reg [15:0] RD
);
	reg [15:0] words [0:255];
	always @(posedge CLK) if (EN) begin
		for (int i = 0; i < 2; i = i + 1)
			if (WE[i]) words[ADDR][i * 8 +: 8] <= WD[i * 8 +: 8];
		if (RST) RD <= RESET;
		else if (!WE) RD <= words[ADDR];
		else RD <= WRITE_FIRST && &WE ? WD : UNKNOWN;
	end
endmodule
```

The headers have two more meanings than those of other cells:

| Description | Map file | Meaning |
| --- | --- | --- |
| Input as wide as a word | Parameter | The value that a reset loads, here `RESET`. |
| Input | None | A value that nobody knows, here `UNKNOWN`. It may only reach an output, and shows where the cell promises nothing. |

A parameter that is no shape gives the start value of an output register. Each port has
an address, enables and options of its own, and all ports of a shape have one width.
An output has at most one register.

A parameter that an `initial` statement copies to the words gives their contents, with the
first word in the lowest bits. The map file has the same parameter, whose default is 0. A cell
without such a parameter holds no memory with initial contents:

```systemverilog
parameter [(WIDTH << ADDRESS)-1:0] CONTENTS = 0

reg [WIDTH-1:0] words [2**ADDRESS-1:0];
initial words = {>>{CONTENTS}};
```

### Map the cells to BELs

The packer needs cells that are BELs of the chip database, with the names of their pins. The
map `bels` of the manifest makes them from the library cells. It also ties the pins that the
design leaves open. A technology without this map has BELs as its cells already.

The packer finds the rest in the wires of the chip database. A pin that the general routing
cannot reach is dedicated, and the cells at both ends of its wires become one cluster, such as
a carry chain. A flip-flop joins the LUT that drives it where wires inside the tile connect them.

The map sets these attributes on a BEL for what the wires do not show:

| Attribute | Content |
| --- | --- |
| `BEL_TYPES` | The BEL types that can hold the cell, with spaces between them. The packer takes the first one that the device has. |
| `FEED_THROUGH` | Marks a cell whose output is its input, before a dedicated pin. The packer removes it when a cell of the same type and attributes drives it. |
| `MODE_<pin>` | The setting of a pin, such as the clock edge. Cells whose pins share a wire need the same one. |
| `TILE_MODE` | The setting of a tile. All cells of the tile that have the attribute need the same one. |

```verilog
module MUXF7 (output O, input I0, I1, S);
	wire low, high;
	(* FEED_THROUGH *) SLICE_LUTX #(.INIT(2'b10)) low_through (.O6(low), .A1(I0));
	(* FEED_THROUGH *) SLICE_LUTX #(.INIT(2'b10)) high_through (.O6(high), .A1(I1));
	SELMUX2_1 _TECHMAP_REPLACE_ (.OUT(O), .\0 (low), .\1 (high), .S0(S));
endmodule
```

A cell that no BEL of the device fits is an error of `eisenjoch place`. The 7-series map has no
BEL for latches and for `MUXF9`.

## Place and route a FABulous project

`eisenjoch` reads a Himbächel chipdb that the FABulous `himbaechel_db` plugin
exports from the fabric model. The plugin lives in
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
  --names my-project/.FABulous/fasm-names.json --output named.bin
```

Then add the [device section](#device-section), which declares the logic cell and the contexts:

```sh
uv run --project "$EISENJOCH" python -m chip_database.fabulous_device_section \
  named.bin chipdb-named.bin
```

`eisenjoch` refuses a chipdb without the section. Without the names, `eisenjoch --fasm` stops before placement.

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
The report also gives the warnings and notes of RustSTA, with the line of the SDC file. Read
them after you change the SDC, because RustSTA ignores a constraint that it cannot use:

```text
warning[D0110]: SDC:2:1: timing exception has no usable '-from', '-through', or '-to' objects
```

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

## Device section

Eisenjoch has no table of devices. It reads the wires of the chip database, and the device
section declares what the wires do not show: the LUTs, the sites, the logic cell with the netlist
cells that it takes, the clock buffers and the contexts. `chip_database.gen_xilinx --bin` writes
the section. Add it once to a database that nextpnr's xilinx generator or FABulous made:

```sh
uv run python -m chip_database.xilinx_device_section nextpnr-xc7a100t.bin chipdb-xc7a100t.bin
uv run python -m chip_database.fabulous_device_section chipdb-fabulous.bin chipdb.bin
```

Rust programs call `with_fabulous_device_section` of the crate [`eisenjoch-db`](crates/eisenjoch-db).

A section of an older format is refused. Make it again from the database without the section.

The generator of another device passes a `DeviceSection` to `add_device_section`:

```python
from pathlib import Path

from eisenjoch.chipdb import DeviceSection, LutType, add_device_section

lut = LutType(bel_type="LUT4", inputs=["I[0]", "I[1]", "I[2]", "I[3]"], output="F")
chipdb = Path("chipdb.bin")
chipdb.write_bytes(
    add_device_section(chipdb.read_bytes(), section=DeviceSection(luts=[lut]))
)
```

`inputs` gives the pins in the order of the table address. `INIT` holds the table, or the
parameter that `table` names. A device with sites also needs a `DeviceTileType` for each tile
type that has one. The FASM names of the database stay. A database without the section loads,
and the engine then knows no LUTs and no sites.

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
uv run --extra cli eisenjoch --chipdb chipdb-named.bin \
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
