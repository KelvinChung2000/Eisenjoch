"""Chip database generators. Run each as `uv run python -m chip_database.<module>`.

`himbaechel_dbgen` comes from `$EISENJOCH_UPSTREAM`, or the `third_party/nextpnr` submodule.
"""

import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
UPSTREAM = Path(os.environ.get("EISENJOCH_UPSTREAM") or ROOT / "third_party/nextpnr")
FIXTURES = ROOT / "crates/eisenjoch/tests/fixtures"

sys.path.append(str(UPSTREAM / "himbaechel"))
sys.path.append(str(UPSTREAM / "himbaechel/uarch/xilinx/gen"))
