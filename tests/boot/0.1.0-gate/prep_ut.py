#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Unit tests for the S85i-PREP boot-cell evidence verifier.

Run: python3 tests/boot/0.1.0-gate/prep_ut.py

These tests pin the evidence-bundle contract before any cell is measured: the exact
summary columns, five rows per cell, a serial log per run, image and firmware hashes,
the login marker on a clean run, the stage of a failed run and the S85i-X86 baseline
comparison. They never boot a guest.
"""

import io
import json
import pathlib
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout

import prep

LOADER = "loader: RavenBSD loader 0.1 (x86_64)\r\n"
KERNEL = "RavenBSD kernel 0.1 (x86_64) 73a8f0d2b 2026-12-04\r\n"
LOGIN = "login: "
PROMPT = "raven# "
HASH = "a" * 64
IMAGE = "/media/bo/Rustworx/work/ravenbsd-minions/otto/ravenbsd/build/boot-gate/x86_64-release.img"
OVMF = "/usr/share/OVMF/OVMF_CODE_4M.fd"


def serial(stage):
    text = ""
    for name, value in (
        ("loader", LOADER),
        ("kernel", KERNEL),
        ("login", LOGIN),
        ("password", "Password: "),
        ("prompt", PROMPT),
    ):
        text += value
        if name == stage:
            break
    return text


def write_cell(
    root, cell, failed=(), stage="prompt", failed_stage="kernel", omit_run=None, omit_log=None
):
    cell_dir = root / cell
    cell_dir.mkdir(parents=True, exist_ok=True)
    lines = ["run\tboot_ms\tcomplete_ms\tkernel_ms\tstartup_ms\texit\tlog"]
    artifacts = [f"{HASH}\t{IMAGE}", f"{HASH}\t{OVMF}"]
    for run in range(1, 6):
        log = cell_dir / f"run-{run}.log"
        if run != omit_log:
            log.write_text(serial(failed_stage if run in failed else stage), encoding="utf-8")
        artifacts.append(f"{HASH}\t{cell_dir / f'vars-{run}.fd'}")
        if run == omit_run:
            continue
        exit_code = 1 if run in failed else 0
        values = ("", "", "", "") if run in failed else ("4100", "4300", "900", "2400")
        lines.append("\t".join((str(run), *values, str(exit_code), str(log))))
    (cell_dir / "summary.tsv").write_text("\n".join(lines) + "\n", encoding="utf-8")
    (cell_dir / "artifacts.tsv").write_text("\n".join(artifacts) + "\n", encoding="utf-8")
    return cell_dir


def write_bundle(root, **kwargs):
    write_cell(root, "x86_64-kvm", **kwargs)
    write_cell(root, "x86_64-tcg", **kwargs)


def write_baseline(root):
    for cell, name in (("x86_64-kvm", "kvm-disk-first"), ("x86_64-tcg", "tcg-disk-first")):
        directory = root / name
        directory.mkdir(parents=True)
        stages = {"kernel": 81.027638, "login_abs": 8482.263755, "total": 8836.373324}
        (directory / "summary.json").write_text(
            json.dumps({"stages": stages}), encoding="utf-8"
        )


def run_main(argv):
    out = io.StringIO()
    err = io.StringIO()
    with redirect_stdout(out), redirect_stderr(err):
        code = prep.main(argv)
    return code, out.getvalue(), err.getvalue()


class StatisticsTests(unittest.TestCase):
    def test_odd_count_min_median_max(self):
        self.assertEqual(prep.statistics([900, 700, 800]), (700, 800, 900))

    def test_even_count_median_is_the_mean_of_the_middle_pair(self):
        self.assertEqual(prep.statistics([1200, 800, 1000, 900]), (800, 950, 1200))

    def test_empty_series_is_rejected(self):
        with self.assertRaises(ValueError):
            prep.statistics([])


class BundleTests(unittest.TestCase):
    def test_complete_bundle_passes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_bundle(root)
            code, out, _ = run_main(["--root", str(root)])
            self.assertEqual(code, 0)
            self.assertIn("cell=x86_64-kvm runs=5 clean=5 failed=0", out)
            self.assertIn("cell=x86_64-tcg runs=5 clean=5 failed=0", out)
            self.assertIn("kernel_ms min=900 median=900 max=900", out)

    def test_missing_cell_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_cell(root, "x86_64-kvm")
            code, _, err = run_main(["--root", str(root)])
            self.assertEqual(code, 1)
            self.assertIn("x86_64-tcg", err)

    def test_missing_run_row_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_bundle(root, omit_run=3)
            code, _, err = run_main(["--root", str(root)])
            self.assertEqual(code, 1)
            self.assertIn("five runs", err)

    def test_missing_serial_log_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_bundle(root, omit_log=2)
            code, _, err = run_main(["--root", str(root)])
            self.assertEqual(code, 1)
            self.assertIn("run-2.log", err)

    def test_clean_run_without_login_marker_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_bundle(root, stage="kernel")
            code, _, err = run_main(["--root", str(root)])
            self.assertEqual(code, 1)
            self.assertIn("login marker", err)

    def test_failed_run_is_reported_with_stage(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_bundle(root, failed=(3,))
            code, out, _ = run_main(["--root", str(root)])
            self.assertEqual(code, 0)
            self.assertIn("run=3 exit=1 stage=kernel", out)

    def test_artifacts_without_image_hash_fail(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_bundle(root)
            artifacts = root / "x86_64-kvm" / "artifacts.tsv"
            lines = artifacts.read_text(encoding="utf-8").splitlines()
            artifacts.write_text("\n".join(lines[1:]) + "\n", encoding="utf-8")
            code, _, err = run_main(["--root", str(root)])
            self.assertEqual(code, 1)
            self.assertIn("release image", err)


class BaselineTests(unittest.TestCase):
    def test_baseline_comparison_is_printed(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            base = root / "baseline"
            write_bundle(root / "evidence")
            write_baseline(base)
            code, out, _ = run_main(
                ["--root", str(root / "evidence"), "--baseline-dir", str(base)]
            )
            self.assertEqual(code, 0)
            self.assertIn("compare cell=x86_64-kvm metric=kernel_ms", out)
            self.assertIn("baseline_ms=81", out)

    def test_missing_baseline_fails(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_bundle(root / "evidence")
            code, _, err = run_main(
                ["--root", str(root / "evidence"), "--baseline-dir", str(root / "none")]
            )
            self.assertEqual(code, 1)
            self.assertIn("baseline", err)


if __name__ == "__main__":
    unittest.main(verbosity=2)
