#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Deterministic tests for the S806 boot-stage regression parser."""

import unittest

import stagecheck

CLEAN = [
    "loader: RavenBSD loader 0.1 (aarch64)",
    "boot-stage: entry 8000 us at 8000 us",
    "boot-stage: frame 170000 us at 178000 us",
    "boot-stage: paging 78000 us at 256000 us",
    "boot-stage: heap 26000 us at 282000 us",
    "boot-stage: driver 9000 us at 291000 us",
    "boot-stage: initfs 90000 us at 381000 us",
    "boot-stage: sched 8000 us at 389000 us",
    "boot-stage: gic 1000 us at 390000 us",
    "boot-stage: console 900 us at 390900 us",
    "boot-stage: timer 39000 us at 429900 us",
    "boot-stage: smp 17000 us at 446900 us",
    "boot-stage: banner 2000 us at 448900 us",
    "RavenBSD kernel 0.1 (aarch64) abc123 2026-12-05",
]


def check(lines):
    return stagecheck.check(stagecheck.parse(lines))


class StageCheckTests(unittest.TestCase):
    def test_clean_contract_passes(self):
        self.assertEqual(check(CLEAN), [])

    def test_unrelated_lines_are_ignored(self):
        noisy = CLEAN[:1] + ["svcd: logd up", ""] + CLEAN[1:]
        self.assertEqual(check(noisy), [])

    def test_missing_stage_fails(self):
        lines = [line for line in CLEAN if "paging" not in line]
        self.assertTrue(check(lines))

    def test_out_of_order_stage_fails(self):
        swapped = list(CLEAN)
        swapped[2], swapped[3] = swapped[3], swapped[2]
        self.assertTrue(check(swapped))

    def test_duplicate_stage_fails(self):
        self.assertTrue(check(CLEAN + [CLEAN[2]]))

    def test_whole_archive_scan_fails_the_initfs_cap(self):
        slow = list(CLEAN)
        slow[6] = "boot-stage: initfs 3390000 us at 3661000 us"
        slow[7] = "boot-stage: sched 8000 us at 3669000 us"
        slow[8] = "boot-stage: gic 1000 us at 3670000 us"
        slow[9] = "boot-stage: console 900 us at 3670900 us"
        slow[10] = "boot-stage: timer 39000 us at 3710000 us"
        slow[11] = "boot-stage: smp 17000 us at 3727000 us"
        slow[12] = "boot-stage: banner 2000 us at 3729000 us"
        failures = check(slow)
        self.assertIn("initfs 3390000 us exceeds 300000 us", failures)

    def test_non_monotonic_time_fails(self):
        broken = list(CLEAN)
        broken[1] = "boot-stage: entry 8000 us at 8000 us"
        broken[2] = "boot-stage: frame 170000 us at 100000 us"
        self.assertTrue(check(broken))

    def test_delta_mismatch_fails(self):
        broken = list(CLEAN)
        broken[2] = "boot-stage: frame 170000 us at 178000 us"
        # Keep the order but make the exclusive cost disagree with the cumulative delta.
        broken[3] = "boot-stage: paging 5000 us at 256000 us"
        self.assertTrue(check(broken))

    def test_unknown_stage_fails(self):
        broken = list(CLEAN)
        broken.insert(2, "boot-stage: surprise 1000 us at 9000 us")
        self.assertTrue(check(broken))

    def test_caps_cover_the_emitted_order(self):
        self.assertEqual(stagecheck.ORDER, tuple(stagecheck.CAPS_US))
        self.assertEqual(len(stagecheck.ORDER), len(set(stagecheck.ORDER)))


if __name__ == "__main__":
    unittest.main(verbosity=1)
