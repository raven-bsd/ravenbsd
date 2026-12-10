#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""S966 POSIX AIO conformance runner.

The shared runner owns the probe build, the initfs/overlay and the row parsing. The current
release kernel refuses to spawn a service while the entropy pool is unqualified, so the AIO case
attaches the same virtio-rng device the entropy cases use. The hook only edits the generated
case; no product code and no shared harness file is changed.
"""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT / "tests/conformance/harness"))

import runner  # noqa: E402

_original_write_case = runner.write_case
_original_run_step = runner.run_step

GETTY = ROOT / "tests/conformance/posix-aio/getty.toml"
BASE_INITFS = ROOT / "build/x86_64/initfs.img"
OVERLAY = ROOT / "target/debug/raven-b70-overlay"


def run_step_with_getty(label: str, argv: list[str], timeout: int):
    code, output = _original_run_step(label, argv, timeout)
    if label == "initfs" and code == 0:
        patched = BASE_INITFS.with_suffix(".patched.img")
        subprocess.run(
            [
                str(OVERLAY),
                str(BASE_INITFS),
                str(patched),
                f"/etc/services.d/getty.toml={GETTY}:0644",
            ],
            cwd=str(ROOT),
            check=True,
        )
        patched.replace(BASE_INITFS)
    return code, output


runner.run_step = run_step_with_getty


def write_case_with_entropy(
    topic: str,
    name: str,
    profile: str,
    initfs: Path,
    timeout: int,
    serial: Path,
) -> Path:
    case = _original_write_case(topic, name, profile, initfs, timeout, serial)
    text = case.read_text(encoding="utf-8")
    text = text.replace(
        'expect_exit = "any"\n',
        'expect_exit = "any"\n'
        'qemu_extra = ["-cpu", "max", "-device", "virtio-rng-pci"]\n',
        1,
    )
    case.write_text(text, encoding="utf-8")
    return case


runner.write_case = write_case_with_entropy
sys.argv = [
    "runner.py",
    "--topic",
    "tests/conformance/posix-aio",
    "--service",
    "posix-aio-conformance",
    *sys.argv[1:],
]
raise SystemExit(runner.main())
