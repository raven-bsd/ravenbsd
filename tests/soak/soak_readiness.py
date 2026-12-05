#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Bounded readiness run of the shipped K228 soak harness.

The owner 24 h command (``timeout 90000 make soak-24h`` -> ``scripts/soak.sh``) boots a
release image and supervises one QEMU guest.  A lane cannot spend the owner window, so
this tool exercises the same supervisor (``tests/fixtures/soak/soak_driver.py``) for a
short, recorded window against the deterministic serial stand-in
``tests/soak/fake_qemu.py``.  It verifies that the harness starts, captures cycle
heartbeats, stops cleanly and leaves no child behind, and that an injected missing
heartbeat is detected within the configured threshold with the failing state preserved.

The real guest boot stays the owner's 24 h run; this tool never claims it.
"""

import argparse
import json
import os
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_DRIVER = ROOT / "tests/fixtures/soak/soak_driver.py"
DEFAULT_QEMU = ROOT / "tests/soak/fake_qemu.py"
DEFAULT_CODE = os.environ.get("RAVEN_OVMF_CODE", "/usr/share/OVMF/OVMF_CODE_4M.fd")
DEFAULT_VARS = os.environ.get("RAVEN_OVMF_VARS", "/usr/share/OVMF/OVMF_VARS_4M.fd")
MODE_DEFAULTS = {
    "dry-run": {"duration": 60, "interval": 20, "stall": 80, "stall_after": 0},
    "inject-stall": {"duration": 30, "interval": 5, "stall": 10, "stall_after": 1},
}


def utc_stamp():
    return datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")


def git_head():
    try:
        return subprocess.run(
            ["git", "rev-parse", "HEAD"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        return "unknown"


def git_status():
    try:
        return subprocess.run(
            ["git", "status", "--porcelain"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout
    except (OSError, subprocess.CalledProcessError):
        return ""


def parse_args(argv):
    parser = argparse.ArgumentParser(
        description="Bounded readiness run of the shipped soak harness.",
    )
    parser.add_argument("--mode", choices=sorted(MODE_DEFAULTS), required=True)
    parser.add_argument("--out", help="evidence directory (default: build/soak/readiness/<mode>-<utc>)")
    parser.add_argument("--duration", type=int, help="workload duration in seconds")
    parser.add_argument("--interval", type=int, help="seconds between cycles")
    parser.add_argument("--stall", type=int, help="missing-heartbeat threshold in seconds")
    parser.add_argument("--driver", default=os.environ.get("SOAK_READINESS_DRIVER", str(DEFAULT_DRIVER)))
    parser.add_argument("--qemu", default=str(DEFAULT_QEMU))
    parser.add_argument("--code", default=DEFAULT_CODE)
    parser.add_argument("--vars", default=DEFAULT_VARS)
    return parser.parse_args(argv)


def resolve_inputs(args):
    defaults = MODE_DEFAULTS[args.mode]
    inputs = {
        "duration": args.duration if args.duration is not None else defaults["duration"],
        "interval": args.interval if args.interval is not None else defaults["interval"],
        "stall": args.stall if args.stall is not None else defaults["stall"],
        "stall_after": defaults["stall_after"],
    }
    if inputs["duration"] <= 0 or inputs["interval"] <= 0 or inputs["stall"] <= 0:
        raise SystemExit("soak-readiness: duration, interval and stall must be positive")
    expected = inputs["duration"] // inputs["interval"]
    if expected < 1:
        raise SystemExit("soak-readiness: duration must cover at least one interval")
    inputs["expected_cycles"] = expected
    if args.mode == "inject-stall":
        if not 1 <= inputs["stall_after"] <= expected:
            raise SystemExit("soak-readiness: stalled cycle is outside the cycle window")
        inputs["silence"] = max(2 * inputs["stall"], inputs["stall"] + 5)
    else:
        inputs["silence"] = 0
    return inputs


def check_tools(args):
    for label, path in (("driver", args.driver), ("qemu", args.qemu), ("OVMF code", args.code), ("OVMF vars", args.vars)):
        if not Path(path).is_file():
            raise SystemExit(f"soak-readiness: {label} not found: {path}")
    if not os.access(args.qemu, os.X_OK):
        raise SystemExit(f"soak-readiness: qemu is not executable: {args.qemu}")


def prepare_out(args):
    if args.out:
        out = Path(args.out).resolve()
    else:
        out = (ROOT / "build/soak/readiness" / f"{args.mode}-{utc_stamp()}").resolve()
    out.mkdir(parents=True, exist_ok=True)
    if any(out.iterdir()):
        raise SystemExit(f"soak-readiness: evidence directory is not empty: {out}")
    return out


def run_driver(args, inputs, out, head):
    env = os.environ.copy()
    env.update(
        {
            "SOAK_FAKE_QEMU_MODE": "stall" if args.mode == "inject-stall" else "normal",
            "SOAK_FAKE_QEMU_CYCLES": str(inputs["expected_cycles"]),
            "SOAK_FAKE_QEMU_INTERVAL": str(inputs["interval"]),
            "SOAK_FAKE_QEMU_STALL_AFTER": str(inputs["stall_after"] or 1),
            "SOAK_FAKE_QEMU_STALL_SILENCE": str(inputs["silence"] or 1),
            "SOAK_FAKE_QEMU_PIDFILE": str(out / "fake-qemu.pid"),
        }
    )
    argv = [
        sys.executable,
        args.driver,
        "--image", str(out / "readiness.img"),
        "--qemu", args.qemu,
        "--code", args.code,
        "--vars", args.vars,
        "--duration", str(inputs["duration"]),
        "--interval", str(inputs["interval"]),
        "--stall", str(inputs["stall"]),
        "--out", str(out),
        "--profile", "readiness",
        "--commit", head,
    ]
    # The driver's own workload deadline is duration + 120 s; the extra margin only lets
    # its cleanup finish before this bounded foreground wrapper is killed.
    timeout = inputs["duration"] + 180
    try:
        completed = subprocess.run(
            argv,
            cwd=ROOT,
            env=env,
            capture_output=True,
            text=True,
            timeout=timeout,
        )
        status = completed.returncode
        log = completed.stdout + completed.stderr
    except subprocess.TimeoutExpired as error:
        status = 124
        log = (error.stdout or "") + (error.stderr or "")
    (out / "driver.log").write_text(log, encoding="utf-8")
    return status


def load_summary(out):
    path = out / "summary.json"
    if not path.is_file():
        return None
    return json.loads(path.read_text(encoding="utf-8"))


def load_events(out):
    path = out / "soak.jsonl"
    if not path.is_file():
        return []
    events = []
    for line in path.read_text(encoding="utf-8").splitlines():
        if line.strip():
            events.append(json.loads(line))
    return events


def pid_alive(pid):
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def cleanup_check(out):
    pidfile = out / "fake-qemu.pid"
    if not pidfile.is_file():
        return {"child_pid": None, "orphan": True, "detail": "child pid file missing"}
    try:
        pid = int(pidfile.read_text(encoding="utf-8").strip())
    except ValueError:
        return {"child_pid": None, "orphan": True, "detail": "child pid file is invalid"}
    return {"child_pid": pid, "orphan": pid_alive(pid), "detail": "no child process"}


def heartbeat_check(out, events, inputs):
    cycle_done = [event for event in events if event.get("event") == "cycle_done"]
    serial = out / "serial.log"
    serial_lines = 0
    if serial.is_file():
        serial_lines = sum(1 for line in serial.read_text(errors="replace").splitlines() if "soak-cycle-done:" in line)
    numbers = [event.get("cycle") for event in cycle_done]
    return {
        "start": any(event.get("event") == "start" for event in events),
        "ready": any(event.get("event") == "ready" for event in events),
        "cycle_done_events": len(cycle_done),
        "cycle_done_serial_lines": serial_lines,
        "cycle_numbers": numbers,
        "expected_cycles": inputs["expected_cycles"],
        "complete": numbers == list(range(1, inputs["expected_cycles"] + 1)),
    }


def write_manifest(out):
    entries = []
    for path in sorted(out.rglob("*")):
        if path.is_file():
            entries.append(str(path.relative_to(out)))
    (out / "manifest.json").write_text(json.dumps(entries, indent=2) + "\n", encoding="utf-8")
    return entries


def write_evidence(out, args, inputs, head, status, summary, checks):
    record = {
        "mode": args.mode,
        "inputs": inputs,
        "driver": args.driver,
        "qemu": args.qemu,
        "commit": head,
        "driver_exit": status,
        "summary": summary,
        "checks": checks,
    }
    (out / "readiness.json").write_text(json.dumps(record, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def fail(message):
    print(f"soak-readiness: FAIL {message}", file=sys.stderr)
    return 1


def main(argv):
    args = parse_args(argv)
    inputs = resolve_inputs(args)
    check_tools(args)
    out = prepare_out(args)
    head = git_head()
    before = git_status()

    status = run_driver(args, inputs, out, head)
    summary = load_summary(out)
    events = load_events(out)

    if args.mode == "dry-run":
        heartbeat = heartbeat_check(out, events, inputs)
        cleanup = cleanup_check(out)
        after = git_status()
        checks = {
            "heartbeat": heartbeat,
            "cleanup": cleanup,
            "outside_writes": before != after,
        }
        write_evidence(out, args, inputs, head, status, summary, checks)
        write_manifest(out)
        if status != 0 or summary is None or summary.get("result") != "pass":
            return fail(f"driver did not pass: exit {status} summary={summary and summary.get('result')} evidence={out}")
        if not heartbeat["start"] or not heartbeat["ready"]:
            return fail(f"start or ready heartbeat missing evidence={out}")
        if not heartbeat["complete"] or heartbeat["cycle_done_serial_lines"] != inputs["expected_cycles"]:
            return fail(f"heartbeat capture incomplete: {heartbeat['cycle_done_events']}/{inputs['expected_cycles']} evidence={out}")
        if cleanup["orphan"]:
            return fail(f"child process left behind: {cleanup} evidence={out}")
        if checks["outside_writes"]:
            return fail(f"worktree changed outside the evidence directory evidence={out}")
        print(
            "soak-readiness: dry-run PASS "
            f"duration={inputs['duration']}s interval={inputs['interval']}s "
            f"cycles={heartbeat['cycle_done_events']}/{inputs['expected_cycles']} "
            f"clean_stop=pass orphan=none outside_writes=none evidence={out}"
        )
        return 0

    heartbeat = heartbeat_check(out, events, inputs)
    cleanup = cleanup_check(out)
    after = git_status()
    stalls = [event for event in events if event.get("event") == "stall"]
    last = stalls[-1] if stalls else {}
    checks = {
        "heartbeat": heartbeat,
        "cleanup": cleanup,
        "outside_writes": before != after,
        "stall": {
            "events": len(stalls),
            "threshold_s": last.get("threshold_s"),
            "last_cycle": last.get("last_cycle"),
            "gap_s": last.get("gap_s"),
        },
    }
    write_evidence(out, args, inputs, head, status, summary, checks)
    write_manifest(out)
    if status == 0:
        return fail(f"driver exited 0; the injected stall was not detected evidence={out}")
    if summary is None or summary.get("result") != "stall":
        return fail(f"driver did not report a stall: exit {status} summary={summary and summary.get('result')} evidence={out}")
    if not stalls:
        return fail(f"stall event missing from soak.jsonl evidence={out}")
    if last.get("threshold_s") != inputs["stall"] or last.get("last_cycle") != inputs["stall_after"]:
        return fail(f"stall event does not name the configured state: {last} evidence={out}")
    if cleanup["orphan"]:
        return fail(f"child process left behind: {cleanup} evidence={out}")
    if checks["outside_writes"]:
        return fail(f"worktree changed outside the evidence directory evidence={out}")
    print(
        "soak-readiness: stall injection PASS "
        f"detected=yes threshold={inputs['stall']}s last_cycle={last.get('last_cycle')} "
        f"gap={last.get('gap_s')}s cleanup=pass orphan=none outside_writes=none evidence={out}"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
