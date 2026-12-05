#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Tests for the S862 release gate board reconciliation."""

import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release_board  # noqa: E402

HERE = Path(__file__).resolve().parent
PRODUCT = HERE.parents[2]
COMMIT = "4c54f6466c82cc52f8ece4bd10137a44fcdeb914"

HEADER = "| Gate | State | Commit | Command | Artifact | Owner |\n|---|---|---|---|---|---|\n"


def write_manifest(root, name, **fields):
    """Write one manifest under the evidence root and return its relative path."""
    path = Path(root) / name
    path.parent.mkdir(parents=True, exist_ok=True)
    body = {"gate": "KVM 4", "state": "PASS", "commit": COMMIT,
            "command": "timeout 60 true", "exit": 0,
            "artifacts": ["run.log"], "owner": "stuart"}
    body.update(fields)
    path.write_text(json.dumps(body), encoding="utf-8")
    return path


class BoardFixture(unittest.TestCase):
    """Builds a one-row board in a temporary evidence root."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        (self.root / "run.log").write_text("ok\n", encoding="utf-8")

    def tearDown(self):
        self.tmp.cleanup()

    def board(self, artifact, state="PASS", commit=COMMIT):
        path = self.root / "BOARD.md"
        path.write_text(HEADER + "| KVM 4 | %s | %s | timeout 60 true | %s | stuart |\n"
                        % (state, commit, artifact), encoding="utf-8")
        return path

    def test_valid_pass_row_is_accepted(self):
        write_manifest(self.root, "m.json")
        self.assertEqual(release_board.check_board(self.board("m.json"), self.root), [])

    def test_wrong_commit_artifact_is_rejected(self):
        write_manifest(self.root, "m.json", commit="0" * 40)
        errors = release_board.check_board(self.board("m.json"), self.root)
        self.assertTrue(any("does not match the row" in error for error in errors), errors)

    def test_branch_only_commit_is_rejected(self):
        write_manifest(self.root, "m.json", commit="0" * 40)
        errors = release_board.check_board(self.board("m.json", commit="0" * 40), self.root, PRODUCT)
        self.assertTrue(any("not on origin/master" in error for error in errors), errors)

    def test_branch_only_ancestor_of_candidate_is_rejected(self):
        branch_commit = "d0168941870de9a9d346d5a0cd8046fdd3454ee4"
        write_manifest(self.root, "m.json", commit=branch_commit)
        head = subprocess.run(["git", "-C", str(PRODUCT), "rev-parse", "HEAD"],
                              check=True, text=True, capture_output=True).stdout.strip()
        errors = release_board.check_board(
            self.board("m.json", commit=branch_commit), self.root, PRODUCT, head)
        self.assertTrue(any("not on origin/master" in error for error in errors), errors)

    def test_pass_row_requires_exit_zero(self):
        write_manifest(self.root, "m.json", exit=1)
        errors = release_board.check_board(self.board("m.json"), self.root)
        self.assertTrue(any("PASS row records exit 1" in error for error in errors), errors)

    def test_missing_artifact_is_rejected(self):
        errors = release_board.check_board(self.board("absent.json"), self.root)
        self.assertTrue(any("not a regular file" in error for error in errors), errors)

    def test_state_mismatch_is_rejected(self):
        write_manifest(self.root, "m.json", state="FAIL", exit=1)
        errors = release_board.check_board(self.board("m.json"), self.root)
        self.assertTrue(any("does not match the row" in error for error in errors), errors)

    def test_short_commit_is_rejected(self):
        errors = release_board.check_board(self.board("m.json", commit="4c54f64"), self.root)
        self.assertTrue(any("not a full 40-hex id" in error for error in errors), errors)


def prjmgmt():
    """Return the evidence workspace named by RAVEN_PRJMGMT, if it exists."""
    value = os.environ.get("RAVEN_PRJMGMT")
    if value and Path(value).is_dir():
        return Path(value)
    return None


class MilestoneContract(unittest.TestCase):
    """S862-R02: the M-0.1.0 criterion must match DR-72 and DR-79."""

    def test_focus_is_the_release(self):
        root = prjmgmt()
        if root is None:
            self.skipTest("RAVEN_PRJMGMT is not set")
        text = (root / "tickets" / "MILESTONES.md").read_text(encoding="utf-8")
        self.assertIn("Focus: M-0.1.0", text)

    def test_release_boot_criterion_matches_dr72(self):
        root = prjmgmt()
        if root is None:
            self.skipTest("RAVEN_PRJMGMT is not set")
        text = (root / "tickets" / "MILESTONES.md").read_text(encoding="utf-8")
        row = next(line for line in text.splitlines() if line.startswith("| M-0.1.0 |"))
        self.assertRegex(row, re.compile(r"under 5 s including firmware", re.I))
        self.assertRegex(row, re.compile(r"kernel( startup)? under 1 s", re.I))


class RealBoard(unittest.TestCase):
    """The shipped board reconciles against its own manifests."""

    def test_release_gate_board_passes(self):
        root = prjmgmt()
        if root is None:
            self.skipTest("RAVEN_PRJMGMT is not set")
        board = root / "tickets" / "RELEASE-GATE-BOARD.md"
        if not board.is_file():
            self.fail("release gate board is missing: %s" % board)
        head = subprocess.run(["git", "-C", str(PRODUCT), "rev-parse", "HEAD"],
                              check=True, text=True, capture_output=True).stdout.strip()
        self.assertEqual(release_board.check_board(board, root, PRODUCT, head), [])


if __name__ == "__main__":
    unittest.main()
