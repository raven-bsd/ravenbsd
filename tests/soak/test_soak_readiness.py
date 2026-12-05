#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Black-box tests for scripts/soak-readiness.sh.

The tests run the real soak supervisor against tests/soak/fake_qemu.py for a few seconds,
so they prove start, heartbeat capture, stall detection, cleanup and the no-write bound
without a release image or a product boot.
"""

import json
import os
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/soak-readiness.sh"
DRIVER = Path(
    os.environ.get("SOAK_READINESS_DRIVER", str(ROOT / "tests/fixtures/soak/soak_driver.py"))
)


def run(args, out, timeout=120):
    env = os.environ.copy()
    env["SOAK_READINESS_DRIVER"] = str(DRIVER)
    return subprocess.run(
        ["sh", str(SCRIPT), *args, "--out", str(out)],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )


def read_events(out):
    lines = (out / "soak.jsonl").read_text(encoding="utf-8").splitlines()
    return [json.loads(line) for line in lines if line.strip()]


def child_alive(out):
    pid = int((out / "fake-qemu.pid").read_text(encoding="utf-8").strip())
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    return True


def git_status():
    return subprocess.run(
        ["git", "status", "--porcelain"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    ).stdout


def test_dry_run_captures_heartbeats_stops_cleanly_and_leaves_no_orphan(tmp_path):
    out = tmp_path / "dry-run"
    completed = run(["--dry-run", "--duration", "6", "--interval", "2", "--stall", "10"], out)
    assert completed.returncode == 0, completed.stdout + completed.stderr

    summary = json.loads((out / "summary.json").read_text(encoding="utf-8"))
    assert summary["result"] == "pass"
    assert summary["cycles"] == 3
    assert summary["expected_cycles"] == 3

    events = read_events(out)
    cycles = [event for event in events if event["event"] == "cycle_done"]
    assert [event["cycle"] for event in cycles] == [1, 2, 3]
    assert any(event["event"] == "start" for event in events)
    assert any(event["event"] == "ready" for event in events)

    serial = (out / "serial.log").read_text(encoding="utf-8", errors="replace")
    assert serial.count("soak-cycle-done:") == 3
    assert not child_alive(out)


def test_inject_stall_is_detected_with_failing_state_and_cleanup(tmp_path):
    out = tmp_path / "stall"
    completed = run(["--inject-stall", "--duration", "6", "--interval", "2", "--stall", "2"], out)
    assert completed.returncode == 0, completed.stdout + completed.stderr

    summary = json.loads((out / "summary.json").read_text(encoding="utf-8"))
    assert summary["result"] == "stall"
    assert "threshold 2" in summary["error"]
    assert summary["cycles"] == 1
    assert summary["last_cycle"] == 1

    events = read_events(out)
    stalls = [event for event in events if event["event"] == "stall"]
    assert len(stalls) == 1
    assert stalls[0]["threshold_s"] == 2
    assert stalls[0]["last_cycle"] == 1
    assert stalls[0]["gap_s"] >= 2
    assert not child_alive(out)


def test_evidence_is_written_only_below_the_evidence_directory(tmp_path):
    before = git_status()
    out = ROOT / "build/soak/readiness" / f"pytest-no-writes-{os.getpid()}"
    completed = run(["--dry-run", "--duration", "2", "--interval", "1", "--stall", "10"], out)
    assert completed.returncode == 0, completed.stdout + completed.stderr
    after = git_status()
    assert before == after

    manifest = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
    assert "summary.json" in manifest
    assert "serial.log" in manifest
    for entry in manifest:
        resolved = (out / entry).resolve()
        assert resolved.is_relative_to(out.resolve())

    report = json.loads((out / "readiness.json").read_text(encoding="utf-8"))
    assert report["checks"]["outside_writes"] is False
    assert report["checks"]["cleanup"]["orphan"] is False


def test_help_and_unknown_argument(tmp_path):
    help_run = subprocess.run(
        ["sh", str(SCRIPT), "--help"], cwd=ROOT, capture_output=True, text=True, timeout=30
    )
    assert help_run.returncode == 0
    assert "usage: sh scripts/soak-readiness.sh --dry-run" in help_run.stdout

    bad = subprocess.run(
        ["sh", str(SCRIPT), "--nope"], cwd=ROOT, capture_output=True, text=True, timeout=30
    )
    assert bad.returncode == 2
    assert "unknown argument" in bad.stderr
