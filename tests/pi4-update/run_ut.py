#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the Pi 4 update/rollback gate helpers.

Run: python3 tests/pi4-update/run_ut.py
"""

from __future__ import annotations

import hashlib
import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
RUN = HERE / "run.py"


def load_runner():
    spec = importlib.util.spec_from_file_location("pi4_update_run", RUN)
    if spec is None or spec.loader is None:
        raise SystemExit(f"cannot load {RUN}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


class HelperTests(unittest.TestCase):
    def setUp(self):
        self.run = load_runner()

    def test_sha256_file_matches_the_bytes(self):
        with tempfile.TemporaryDirectory() as temporary:
            path = Path(temporary) / "payload"
            path.write_bytes(b"S864 payload\n")
            expected = hashlib.sha256(b"S864 payload\n").hexdigest()
            self.assertEqual(self.run.sha256_file(path), expected)

    def test_parse_layout_returns_partition_byte_offsets(self):
        line = "pi4-update: GPT ok fat=2048+450560 ufs=452608+524288 total=976929"
        layout = self.run.parse_layout(line)
        self.assertEqual(layout["fat_offset"], 2048 * 512)
        self.assertEqual(layout["fat_bytes"], 450560 * 512)
        self.assertEqual(layout["ufs_offset"], 452608 * 512)
        self.assertEqual(layout["ufs_bytes"], 524288 * 512)

    def test_parse_layout_rejects_missing_layout(self):
        with self.assertRaisesRegex(self.run.CaseFailure, "layout"):
            self.run.parse_layout("pi4-update: FAIL no GPT")

    def test_backup_name_is_next_to_the_image(self):
        self.assertEqual(
            str(self.run.backup_of(Path("/tmp/pi4.img"))),
            "/tmp/pi4.img.upd1-backup",
        )

    def test_fresh_copy_hashes_the_copy(self):
        with tempfile.TemporaryDirectory() as temporary:
            source = Path(temporary) / "source.img"
            source.write_bytes(b"image bytes")
            copy, digest = self.run.fresh_copy(source, Path(temporary), "copy.img")
            self.assertEqual(copy.read_bytes(), b"image bytes")
            self.assertEqual(digest, hashlib.sha256(b"image bytes").hexdigest())


class RunbookTests(unittest.TestCase):
    def setUp(self):
        self.run = load_runner()

    def write_runbooks(self, directory: Path) -> None:
        body = "\n".join(self.run.RUNBOOK_SECTIONS) + "\n"
        for name in self.run.RUNBOOK_FILES:
            (directory / name).write_text(body, encoding="utf-8")

    def test_complete_runbooks_pass(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            self.write_runbooks(directory)
            self.run.runbooks({"runbook_dir": directory}, self.run.Recorder())

    def test_missing_runbook_fails(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            self.write_runbooks(directory)
            (directory / self.run.RUNBOOK_FILES[0]).unlink()
            with self.assertRaisesRegex(self.run.CaseFailure, "runbook missing"):
                self.run.runbooks({"runbook_dir": directory}, self.run.Recorder())

    def test_missing_section_fails(self):
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            self.write_runbooks(directory)
            path = directory / self.run.RUNBOOK_FILES[0]
            path.write_text("# no sections\n", encoding="utf-8")
            with self.assertRaisesRegex(self.run.CaseFailure, "Prerequisites"):
                self.run.runbooks({"runbook_dir": directory}, self.run.Recorder())


if __name__ == "__main__":
    unittest.main()
