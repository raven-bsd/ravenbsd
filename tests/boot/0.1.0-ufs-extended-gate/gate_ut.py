# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the K600-132 RC1 cell gate."""

from __future__ import annotations

import json
import os
import subprocess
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


class LibtoolInstalledResolutionTest(unittest.TestCase):
    """The group-C libtool row runs from the image's installed paths (R04).

    In `--installed` mode the runner sets `PKG_ROOT=/`; the group-C script used
    to derive its mksh consumer from `dirname "$PKG_ROOT"`, which is `/mksh/...`
    in the image and does not exist. The script must prefer the installed
    `$PKG_ROOT/usr/bin/mksh` and keep the staged sibling as the stage-mode path.
    """

    SCRIPT = Path(__file__).resolve().parents[3] / "tests/packages/scripts/group-c/libtool.sh"

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="k600-132-libtool-")
        self.root = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()

    def stub(self, path: Path, marker: str) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"#!/bin/sh\nprintf '%s\\n' {marker}\n")
        os.chmod(path, 0o755)

    def run_script(self, pkg_root: Path) -> subprocess.CompletedProcess:
        env = dict(os.environ, PKG_ROOT=str(pkg_root))
        return subprocess.run(
            ["sh", str(self.SCRIPT)], env=env, capture_output=True, text=True, timeout=30
        )

    def test_installed_layout_uses_the_image_mksh(self):
        image = self.root / "image"
        self.stub(image / "usr/bin/mksh", "installed-mksh")
        (image / "usr/bin/libtool").parent.mkdir(parents=True, exist_ok=True)
        (image / "usr/bin/libtool").write_text("")

        result = self.run_script(image)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("installed-mksh", result.stdout)

    def test_stage_layout_keeps_the_sibling_mksh(self):
        stage = self.root / "stage/libtool"
        (stage / "usr/bin").mkdir(parents=True)
        (stage / "usr/bin/libtool").write_text("")
        self.stub(self.root / "stage/mksh/usr/bin/mksh", "staged-mksh")

        result = self.run_script(stage)

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("staged-mksh", result.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
