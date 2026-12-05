#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Mutation check: relaxing the current-commit test must fail the audit tests.

The mutation replaces the body of ``is_current`` with ``return True`` in a
temporary copy next to ``check.py`` and runs the stale-row test against that
copy.  The mutation is killed only when pytest fails, which is the evidence the
current-commit guard is load-bearing; a surviving mutation exits 3.
"""

from __future__ import annotations

import os
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
CHECK = HERE / "check.py"
TEST = HERE / "test_check.py"
NEEDLE = "    return same_commit(commit, current)\n"


def main() -> int:
    source = CHECK.read_text(encoding="utf-8")
    if source.count(NEEDLE) != 1:
        print("mutation: cannot find the single current-commit return", file=sys.stderr)
        return 2
    mutated = CHECK.with_name(f"check_mutated_{os.getpid()}.py")
    mutated.write_text(source.replace(NEEDLE, "    return True\n"), encoding="utf-8")
    env = os.environ.copy()
    env["GATE_AUDIT_CHECK"] = str(mutated)
    try:
        result = subprocess.run(
            [
                sys.executable,
                "-m",
                "pytest",
                str(TEST),
                "-q",
                "-k",
                "stale_row_marked_met",
            ],
            env=env,
            check=False,
        )
    finally:
        mutated.unlink(missing_ok=True)
    if result.returncode == 0:
        print(
            "mutation survived: the relaxed current-commit check was not caught",
            file=sys.stderr,
        )
        return 3
    print(
        "mutation killed: relaxed current-commit check fails the stale-MET test "
        f"(pytest exit {result.returncode})"
    )
    return result.returncode


if __name__ == "__main__":
    raise SystemExit(main())
