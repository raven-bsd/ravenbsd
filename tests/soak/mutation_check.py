#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""S868 mutation check: disable the soak stall detector and run the stall test.

The detector in tests/fixtures/soak/soak_driver.py is replaced in a temporary copy only;
the tested tree is not modified.  The stall test must then fail, so the pytest exit code
propagates as the mutation result (nonzero expected).
"""

import os
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DRIVER = ROOT / "tests/fixtures/soak/soak_driver.py"
NEEDLE = (
    "    def stalled(self, now=None):\n"
    "        return self.gap(now) > self.stall_seconds\n"
)
REPLACEMENT = "    def stalled(self, now=None):\n        return False\n"


def main():
    source = DRIVER.read_text(encoding="utf-8")
    if source.count(NEEDLE) != 1:
        print("mutation-check: detector body not found exactly once", file=sys.stderr)
        return 2
    with tempfile.TemporaryDirectory(prefix="soak-mutation.") as work:
        mutated = Path(work) / "soak_driver.py"
        mutated.write_text(source.replace(NEEDLE, REPLACEMENT), encoding="utf-8")
        env = os.environ.copy()
        env["SOAK_READINESS_DRIVER"] = str(mutated)
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        print(f"mutation-check: detector disabled in {mutated}", flush=True)
        completed = subprocess.run(
            [sys.executable, "-m", "pytest", "tests/soak", "-q", "-k", "inject_stall"],
            cwd=ROOT,
            env=env,
        )
        return completed.returncode


if __name__ == "__main__":
    sys.exit(main())
