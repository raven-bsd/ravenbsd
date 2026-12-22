# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Replay carrier timings without launching the paired guests."""
from pathlib import Path
import runpy
import unittest
from unittest.mock import Mock

verify = runpy.run_path(str(Path(__file__).with_name("linux-peer.py")))["verify_progress"]


class Progress(unittest.TestCase):
    def replay(self, warning="", delay=0):
        labels = ["joined", "backup", "restored", "wired"]
        rows = [f"{i + (delay if i > 5 else 0):.2f}  pi4-radio  passive {i // 4} {labels[i % 4]}"
                for i in range(12)]
        rows.append(f"{12 + delay:.2f}  pi4-radio  passive 3 cycles 196608 bytes verified")
        verify(Mock(read_text=Mock(return_value="\n".join(rows + [warning]))))

    def test_slow_only(self):
        with self.assertRaisesRegex(RuntimeError, "TX warnings=0, slowest stage=3.01s"):
            self.replay(delay=2.01)

    def test_pressure_only(self):
        for warning in ("TX buffers exhausted", "TX ring full", "TX ring layout rejected"):
            with self.subTest(warning=warning), self.assertRaisesRegex(RuntimeError, "TX warnings=1"):
                self.replay("004.20  netd  " + warning)

    def test_exact_limit(self):
        self.replay(delay=2)


if __name__ == "__main__":
    unittest.main()
