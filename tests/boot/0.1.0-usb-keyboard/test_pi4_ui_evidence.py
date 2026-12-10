# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""P4-READY-HDMI acceptance-packet checks.

Runs the host-only provider/profile gate and the owner plan. These tests never
touch a board, an image or a photo; the real HDMI/USB/UART result remains the
owner's capture.
"""

from __future__ import annotations

import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SCRIPT = ROOT / "scripts" / "pi4-ui-evidence.sh"


def run(*arguments: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["sh", str(SCRIPT), *arguments],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )


def test_strict_host_only_requires_the_userspace_provider_and_passes() -> None:
    result = run("--strict", "--host-only")
    assert result.returncode == 0, result.stdout + result.stderr
    assert "provider fb:console present (userspace)" in result.stdout
    assert "provider kbd:console present" in result.stdout
    assert "profile wiring fbconsd present" in result.stdout
    assert "board evidence BLOCKED" in result.stdout


def test_plan_lists_the_exact_owner_sequence_without_claiming_it() -> None:
    result = run("--plan")
    assert result.returncode == 0, result.stdout + result.stderr
    text = result.stdout
    for expected in (
        "HDMI text login and USB keyboard login",
        "wrong-password refusal",
        "brush prompt",
        "ping 8.8.8.8",
        "UART fallback",
        "owner capture",
    ):
        assert expected in text, f"plan is missing {expected!r}"
    assert "board evidence stays owner-blocked" in text
