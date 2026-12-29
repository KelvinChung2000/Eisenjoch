# nextpnr baseline comparison harness

A synthetic fabric that **nextpnr and Eisenjoch both read**, to check ported algorithms
against the real tool.

## Why a shared database was not free

Eisenjoch could already parse a himbaechel chipdb, but no one file suited both tools:

- A stock chipdb omits the strings the arch already knows. Ids `1..known_id_count` come from the
  uarch's `constids.inc`, compiled into the C++ binary.
- The Eisenjoch loader rejected such a file and demanded one with `known_id_count = 0`.
- C++ nextpnr aborts on those files (`idstring.cc:45`, duplicate id registration).

`ChipDb::load_with_known_constids` adds the arch's `constids.inc` at load time, as C++ does.
One `.bin` now feeds both tools, and stock vendor chipdbs became readable too.

## What the comparison proves

Both sides read the same fabric **and the same placement**, then compute wirelength.
The reference numbers come from nextpnr calling its own `get_net_metric` (see `patches/`).

`MetricType::WIRELENGTH` skips timing weighting in both tools, so these are integer HPWL.
They match **exactly**: 169 nets, total wirelength 203. An off-by-one here is a defect.

This checks the ported wirelength model, the arch-API shim below it and the database bridge.
It does **not** compare placer against placer, because the nextpnr placer bodies are not ported.

## Setup

The pinned reference is upstream YosysHQ nextpnr `main` @ `4d235150`.

```bash
export EISENJOCH_UPSTREAM=~/nextpnr-upstream
git -C ~/nextpnr worktree add "$EISENJOCH_UPSTREAM" 4d235150
cd "$EISENJOCH_UPSTREAM"
git apply /path/to/eisenjoch/tools/npnr_compare/patches/0001-dump-net-metric.patch
git apply /path/to/eisenjoch/tools/npnr_compare/patches/0002-optional-lutff-pack.patch
git apply /path/to/eisenjoch/tools/npnr_compare/patches/0003-optional-refine.patch
cmake -B build -DARCH=himbaechel -DHIMBAECHEL_UARCH=example \
      -DBUILD_PYTHON=OFF -DCMAKE_BUILD_TYPE=Release
cmake --build build -j
```

`0001` adds `--dump-net-metric <file>`, which writes `<net>\t<wirelength>` per net plus a
total. It only reads the design.

`0002` adds `NPNR_NO_LUTFF_PACK=1`, which removes the example uarch's LUT4->DFF pairing
constraint. It answers how much of the placement gap is packing: about -1.7%, so packing
slightly *hurts* nextpnr's wirelength.

Set it on both sides to route an Eisenjoch placement. `constrain_cell_pairs` runs in `pack()`,
after the JSON frontend has bound our bels, and rejects a placement without `delta_z=1`.

`0003` adds `NPNR_NO_REFINE=1`, which skips the SA pass after legalisation. HeAP always refines
(`placer_heap.cc:402-412`), so every wirelength that nextpnr reports is after refinement.
With the patch, nextpnr gives both the input and the target of a refiner under test.

On the 20x20 fabric at seed 1, unpacked, HeAP legalises to 2379 and refines to 1825.
Post-route Fmax goes from 40.62 to 44.07 MHz.

## Checking placement legality

`check_slice_legality.py <placed.json>` counts violations of the example uarch's `slice_valid`
rule without nextpnr. It works on any placed JSON, also on one from our own placer.
nextpnr aborts *before* routing on an illegal placement, with a long unsorted warning list.

The count agrees with nextpnr in both directions. A placement with 248 `post-placement validity
check failed` warnings has 124 illegal slices, which is 248/2. The 10 placements that nextpnr
routed have 0.

## Regenerating

```bash
./regen.sh                        # defaults: 12x12 fabric, W=16, seed 1, heap
SIZE=24 WIDTH=32 SEED=7 ./regen.sh
```

`regen.sh` reads the checkout from `EISENJOCH_UPSTREAM` and stops when it is unset. It writes to
`out/` and copies the four files of the Rust test to
`crates/eisenjoch/tests/fixtures/npnr_baseline/`.

Then:

```bash
cargo test --test npnr_baseline_compare
```

## Fabric and design notes

The fabric is upstream's `example` uarch. `gen_shared_chipdb.py` imports `example_arch_gen.py`
and changes only the grid size. A lookalike would not load, because the C++ uarch has its bel
types, wire names and constids compiled in.

That fabric forces three things about the design:

- **No constant-driven top-level outputs.** The uarch rejects them, so the `blinky.v` of nextpnr
  does not work here.
- **The clock buffer is pinned to `X1Y0/IO0`.** Only that tile has the `GCLK_OUT` pip that feeds
  the clock ladder. Without the constraint, routing fails.
- **`iopadmap` inserts the IO buffers.** The uarch trims nextpnr's own IOBs and assumes that
  synthesis inserted them.
