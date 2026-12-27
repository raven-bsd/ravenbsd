# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""Run with python3 tests/boot/pi4-image/early_ut.py after a Pi release build."""

import os
from pathlib import Path
import re
import subprocess
import unittest


class EarlyBootTests(unittest.TestCase):
    def test_no_high_half_call_before_mmu(self):
        # Size optimization can outline even a range check into high .text.
        # Check the linked code: a host build or source check cannot see this.
        default = Path(__file__).resolve().parents[3] / (
            "build/work-pi4/src/build/cargo/kernel-aarch64-pi4/aarch64-unknown-none-softfloat/"
            "release/raven-kernel"
        )
        disassembly = subprocess.check_output(
            ["llvm-objdump", "-d", "--no-show-raw-insn", "-j", ".text.boot",
             os.environ.get("RAVEN_PI4_ELF", default)],
            text=True,
        )
        _, entry, code = disassembly.partition("<pi4_early>:")
        self.assertTrue(entry, "missing low-linked Pi entry")
        parts = re.split(r"\bmsr\s+sctlr_el1,", code, maxsplit=1, flags=re.I)
        self.assertEqual(len(parts), 2, "missing MMU enable")
        for line in parts[0].splitlines():
            self.assertNotRegex(line, r"\bblr\b|<[^>]*Thunk[^>]*>")


if __name__ == "__main__":
    unittest.main()
