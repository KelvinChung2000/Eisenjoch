#!/bin/bash
# Generate the example arch chipdb binary with bbasm from the third_party/nextpnr build.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$SCRIPT_DIR/../../../.." && pwd)"
BBASM="${BBASM:-$REPO/build/nextpnr/bba/bbasm}"
[ -x "$BBASM" ] || {
    echo "missing $BBASM: run 'cmake --build build/nextpnr --target bbasm' after README.md's cmake configure, or set BBASM" >&2
    exit 1
}

echo "Generating BBA..."
uv run python "$SCRIPT_DIR/gen_example_chipdb.py" "$SCRIPT_DIR/example.bba"

echo "Assembling binary..."
"$BBASM" --le "$SCRIPT_DIR/example.bba" "$SCRIPT_DIR/example.bin"

rm -f "$SCRIPT_DIR/example.bba"
echo "Done: $SCRIPT_DIR/example.bin ($(wc -c < "$SCRIPT_DIR/example.bin") bytes)"
