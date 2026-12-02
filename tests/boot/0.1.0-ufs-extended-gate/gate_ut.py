# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the K600-132 RC1 cell gate."""

from __future__ import annotations

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import gate  # noqa: E402


def touch(path: Path, data: bytes = b"x", mode: int = 0o755) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    os.chmod(path, mode)
    return path


class PayloadFilesTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="k600-132-gate-")
        self.build = Path(self.tmp.name) / "build" / "rc1"
        self.payload = self.build / "payload"

    def tearDown(self):
        self.tmp.cleanup()

    def test_trees_and_injected_files_are_both_staged(self):
        touch(self.payload / "usr" / "bin" / "grep", b"grep", 0o755)
        touch(self.payload / "usr" / "share" / "man" / "man1" / "grep.1", b"man", 0o644)
        manifest = {
            "trees": [{"src": "build/rc1/payload/usr/bin", "path": "/usr/bin"}],
            "injected": ["/usr/share/man/man1/grep.1"],
        }
        rows = gate.payload_files(Path(self.tmp.name), self.payload, manifest)
        self.assertEqual(
            [(path, str(source), mode) for path, source, mode in rows],
            [
                ("/usr/bin/grep", str(self.payload / "usr/bin/grep"), 0o755),
                (
                    "/usr/share/man/man1/grep.1",
                    str(self.payload / "usr/share/man/man1/grep.1"),
                    0o644,
                ),
            ],
        )

    def test_an_empty_manifest_is_a_failure(self):
        with self.assertRaises(gate.GateFailure):
            gate.payload_files(Path(self.tmp.name), self.payload, {"trees": [], "injected": []})


class FixtureTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="k600-132-gate-")
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_suite_scripts_are_the_fixtures(self):
        directory = self.root / "tests" / "packages" / "scripts" / "seed"
        touch(directory / "dash.sh", b"#!/bin/sh\n")
        touch(directory / "tar.sh", b"#!/bin/sh\n")
        self.assertEqual(
            [path.name for path in gate.suite_fixtures(self.root, "seed")],
            ["dash.sh", "tar.sh"],
        )

    def test_a_suite_without_scripts_is_a_named_failure(self):
        with self.assertRaises(gate.GateFailure) as raised:
            gate.suite_fixtures(self.root, "group-z")
        self.assertIn("group-z", str(raised.exception))


class InstalledRunsTest(unittest.TestCase):
    def test_group_suite_wins_and_seed_covers_the_rest(self):
        suites = {
            "seed": {"dash", "sed", "grep", "tar", "gzip"},
            "group-b": {"grep", "python3"},
            "group-c": {"gzip", "tar"},
        }
        self.assertEqual(
            gate.installed_runs(["dash", "sed", "grep", "tar", "gzip"], suites),
            [("group-b", ["grep"]), ("group-c", ["gzip", "tar"]), ("seed", ["dash", "sed"])],
        )

    def test_seed_is_the_fallback_when_the_group_suite_is_absent(self):
        suites = {"seed": {"dash", "sed", "grep", "tar", "gzip"}}
        self.assertEqual(
            gate.installed_runs(["dash", "grep"], suites),
            [("seed", ["dash", "grep"])],
        )

    def test_a_staged_package_without_any_suite_is_named(self):
        with self.assertRaises(gate.GateFailure) as raised:
            gate.installed_runs(["nosuchpkg"], {"seed": {"dash"}})
        self.assertIn("nosuchpkg", str(raised.exception))


class ManifestTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="k600-132-gate-")
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def test_missing_inputs_are_named(self):
        with self.assertRaises(gate.GateFailure) as raised:
            gate.require_inputs([self.root / "absent"], "setup")
        self.assertIn("absent", str(raised.exception))

    def test_read_manifest_parses_json(self):
        path = self.root / "manifest.json"
        path.write_text(json.dumps({"ufs_size": 1024, "green": []}))
        self.assertEqual(gate.read_manifest(path)["ufs_size"], 1024)


if __name__ == "__main__":
    unittest.main(verbosity=2)
