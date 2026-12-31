# Eisenjoch - FPGA Place-and-Route

Eisenjoch's own place-and-route algorithms in Rust, exposed as the `eisenjoch`
Python package and CLI. The `nextpnr-upstream` crate runs upstream nextpnr's
Himbächel flow from Rust through a native bridge that loads the Himbächel core
as a shared library.

## Build and Run

### Python Environment

Use UV for all Python dependency management. `uv run` manages `.venv/` at the
repository root and creates it on first use, so a fresh worktree has none until
then.

Always run Python through UV:
```
uv run python <script>
```
Never invoke the system Python directly (e.g., `/usr/bin/python3.12`).

The project requires Python >= 3.14. PyO3 below 0.26 refuses to build against
anything newer than 3.13; the workspace pins 0.29.

### Building the Rust Extension

`uv run` builds the extension through maturin and rebuilds it whenever the
Rust sources change, so no manual step is normally needed:
```
uv run python <script>
```

To build the extension on its own, point PyO3 at the venv interpreter:
```
PYO3_PYTHON="$PWD/.venv/bin/python3" cargo build --release -p eisenjoch-python
```
maturin installs the result as `python/eisenjoch/eisenjoch.cpython-<tag>.so`.
Extensions built for an older interpreter are simply ignored: CPython only
loads the `.so` whose tag matches the running interpreter.

### Building the upstream bridge

The `nextpnr-upstream` crate needs a bridge library built from the pinned
`third_party/nextpnr` submodule. README.md carries the cmake invocation and the
parity test against upstream's own executable.

### Running Benchmarks

Run benchmarks with UV, not bare Python:
```
uv run python benchmark/drivers/<benchmark_script>.py
```

## Project Structure

- `crates/eisenjoch/` - Eisenjoch's own place-and-route library (Rust)
- `crates/eisenjoch-db/` - netlist, Yosys frontend, the `pnr` dialect of MLIR (`src/dialect/`, no
  MLIR library) and Eisenjoch's `ChipDb`, on top of the `himbaechel-chipdb` reader
- `crates/eisenjoch-synth/` - synthesis on CIRCT's hw, comb and seq dialects, with the sv-elab bridge in
  `native/`. Its ignored tests need `CIRCT_ROOT`, `EISENJOCH_SV_ELAB` and `Z3_LIBRARY`. The
  `synthesis.yml` workflow runs them
- `technologies/` - the cells, maps, delays and measured costs that synthesis maps to (xc7, FABulous)
- `crates/himbaechel-chipdb/` - reader for nextpnr-himbaechel chip databases and their FASM section
- `crates/himbaechel-device/` - device layer on that reader: names, sites, nodes and route search.
  fasmpp uses both crates. They depend on no `fasm` or `eisenjoch` crate, and a test checks it
- `crates/himbaechel-fixtures/` - small invented fabrics for tests, as code and as files in `data/`
- `crates/chipdb-layout/` - checks the `himbaechel-chipdb` structs against upstream's `chipdb.h`
- `crates/nextpnr-upstream/` - native bridge to upstream nextpnr's Himbächel core
- `crates/eisenjoch-python/` - PyO3 Python bindings for `crates/eisenjoch`
- `python/eisenjoch/` - Python package (scripting API, CLIs, FASM names for chipdb generators, SDF
  export, config-loop breaking)
- `benchmark/` - benchmark designs and the scripts in `benchmark/drivers/` that run them.
  `compare.py <preset>` compares placer and router arms. Add a preset, not another script
- `chip_database/` - chipdb generators (example, xc7, UltraScale) and their tests. Run one with
  `uv run python -m chip_database.<module>`
- `chip_database/{xilinx,fabulous}_device_section.py` - add the device section: the facts of a device that its wires
  do not show. `uv run python -m chip_database.<module> <in.bin> <out.bin>`. Eisenjoch refuses a database without it
- `lint/` - the lint command, the ast-grep rules and their tests
- `third_party/nextpnr` - submodule pinning the upstream revision

## Linting

CI's lint job runs one command, and a change is ready when it passes:
```
lint/run.sh          # check
lint/run.sh --fix    # apply the automatic fixes first
```
- `Cargo.toml` `[workspace.lints]` and `clippy.toml` hold the Rust rules.
- `pyproject.toml` `[tool.ruff]` and `[tool.ty]` hold the Python rules.
- `lint/rules/` holds the ast-grep rules for what those tools cannot express. `lint/tests/` tests each one.

`crates/eisenjoch/src` names no architecture and no cell or BEL of one, and the rule `rust-no-architecture-name`
checks it. Such names belong in `chip_database/`, `technologies/` and the tests.

Silence a rule only on the one item that needs it, with `#[expect(..., reason = "...")]` or
`# noqa: <code>`. When a review finds a new kind of mistake, add a rule for it.

## Testing

The Rust suite is the real one:
```
cargo test --workspace --release --no-fail-fast
```

The Python tests open the files in `crates/himbaechel-fixtures/data/`, and
`examples/add_fasm_names.py` gives the same names as `source-first.bin`. After a
change to those fabrics, write the files again:
```
cargo run -p himbaechel-fixtures
```

The `nextpnr-upstream` parity test is `#[ignore]`d and needs a cmake build of
upstream. README.md gives the command.

Use `pytest` for Python tests and `pytest-mock` for mocking. Run via:
```
uv run pytest
```
The Python unit tests cover the chipdb generators (`chip_database/test/`),
the ISPD benchmark import (`benchmark/drivers/test_*.py`) and the Python package
(`python/eisenjoch/tests/`). The
generators import `himbaechel_dbgen` from `$EISENJOCH_UPSTREAM`, falling back to the
`third_party/nextpnr` submodule. The other scripts under
`benchmark/drivers/` are benchmark drivers that need a chipdb; keep
them out of `test_*.py` names so pytest does not collect them.
