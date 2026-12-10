#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Deterministic aarch64 login-to-brush phase attribution.

The parser reads the serial transcript of one boot and attributes the boot to a
fixed, ordered phase timeline.  It never invents a phase: a phase that has no
serial marker is the first missing step, and a marker that arrives out of order
is recorded as an ordering violation instead of being counted as progress.

Cost accounting is exclusive.  The phase table uses the boundaries between
consecutive phases exactly once, so no interval is counted twice.  The service
table is a decomposition *inside* the services phase and is reported separately;
it is not added to the phase total.  IPC stage counters (``k147``/``s125``/
``s40``), the log ring and the service counters are read-only inputs; a source
that produced no line for this boot is reported as a gap, never estimated.

Usage:
    python3 attribution.py --transcript <file.jsonl> [--json]
    python3 attribution.py --serial <file>

Exit codes: 0 an attribution was produced (boot may still be FAIL); 2 usage.
"""

import argparse
import json
import re
import sys

# Ordered phase timeline.  ``prompt`` is the successful end state.
PHASES = (
    "loader",
    "kernel",
    "services",
    "getty",
    "auth_prompt",
    "auth_password",
    "welcome",
    "prompt",
)

PHASE_OPERATION = {
    "loader": "loader banner printed",
    "kernel": "kernel banner printed",
    "services": "bootstrap service plan started",
    "getty": "getty service reported up",
    "auth_prompt": "getty presented the login prompt",
    "auth_password": "getty presented the password challenge",
    "welcome": "login completed and the console welcome banner was printed",
    "prompt": "brush prompt \"raven# \" written",
}

PHASE_CLASS = {
    "loader": "storage/loader",
    "kernel": "kernel",
    "services": "service execution",
    "getty": "console",
    "auth_prompt": "console",
    "auth_password": "blocked syscall/IPC",
    "welcome": "service execution",
    "prompt": "console",
}

# The marker for each phase.  ``welcome`` must be the console banner, not the
# earlier "Welcome to RavenBSD 0.1 aarch64" boot banner.
MARKERS = (
    ("loader", re.compile(r"^loader: RavenBSD loader 0\.1 \(")),
    ("kernel", re.compile(r"^RavenBSD kernel 0\.1 \(")),
    ("services", re.compile(r"^svcd: bootstrap plan:")),
    ("getty", re.compile(r"^svcd: getty up$")),
    ("auth_prompt", re.compile(r"(?:^|\s)login:")),
    ("auth_password", re.compile(r"(?i)password:")),
    ("welcome", re.compile(r"^Welcome to the RavenBSD console\.$")),
    ("prompt", re.compile(r"raven# ")),
)

TERMINAL = re.compile(
    r"(?i)(panic|EXCEPTION|SegmentOutsideUserRange|BadElf|Traceback|"
    r"init exited \(|kernel fault|unhandled trap)"
)

SERVICE_STARTED = re.compile(r"^([0-9]+(?:\.[0-9]+)?)\s+(\S+):\s+started$")
SERVICE_UP = re.compile(r"^svcd:\s+(\S+)\s+up$")
SERVICE_TIMING = re.compile(r"^svcd:\s+(\S+)\s+timing:\s+(.+)$")
TIMING_FIELD = re.compile(r"([a-z_-]+)=([^\s]+)")

IPC_READ = re.compile(
    r"^k147 rt op=(\w+) len=(\d+) capture=(\d+) new=(\d+) submit=(\d+) wait=(\d+) total=(\d+)$"
)
IPC_CALL = re.compile(
    r"^k147 rt op=(\w+) req=(\d+) resp=(\d+) capture=(\d+) new=(\d+) submit=(\d+) wait=(\d+) total=(\d+)$"
)
IPC_SEND = re.compile(r"^k147 send id=(\d+) status=(\d+) result=(-?\d+) total=(\d+)$")
CAPTURE_PAIR = re.compile(r"^s125: call pair id=(\d+) .* active=(\d+) peak=(\d+)$")
CAPTURE_DONE = re.compile(
    r"^s125: call done id=(\d+) status=(\d+) result=(-?\d+) active=(\d+) peak=(\d+) "
    r"acquires=(\d+) releases=(\d+)$"
)
CAPTURE_EXIT = re.compile(r"^s40: exit .*captures=(\d+)")
K449 = re.compile(r"^(K449-[A-Z]+) ")
GUEST_STAMP = re.compile(r"^([0-9]{9,}\.[0-9]+)\s+")
PROCESS_START = re.compile(r"^process: starting (.+)$")
PROCESS_ENTRY = re.compile(r"^process: (\S+) entry=0x([0-9a-fA-F]+) sp=0x([0-9a-fA-F]+)$")
DTRACE_TID = re.compile(r"\btid=(\d+)\b")

# Counter sources the ticket names.  A source with no matching line is a gap.
COUNTER_SOURCES = (
    ("ipc-router-stage", "kernel/src/ipc/router.rs k147"),
    ("capture-slot-pool", "kernel/src/ipc/capture.rs k147/s125/s40"),
    ("service-timing", "kernel/src/metrics.rs svcd timing"),
    ("sched-pagefault", "kernel/src/sched/context.rs page-fault phase counters"),
    ("kstat", "kernel/src/kstat bounded snapshot"),
    ("k449-metrics", "kernel/src/metrics.rs K449 sampler (x86_64 only)"),
    ("dtrace-syscall", "dtrace syscall:entry/syscall:return records"),
)


class Transcript:
    """One serial transcript: text lines with optional host monotonic ns."""

    def __init__(self, lines, times_ns=None):
        if times_ns is not None and len(times_ns) != len(lines):
            raise ValueError("times_ns length does not match lines")
        self.lines = list(lines)
        self.times_ns = list(times_ns) if times_ns is not None else [None] * len(lines)

    @classmethod
    def from_serial(cls, text):
        return cls(text.splitlines())

    @classmethod
    def from_jsonl(cls, text):
        lines = []
        times = []
        for raw in text.splitlines():
            if not raw.strip():
                continue
            entry = json.loads(raw)
            lines.append(entry["line"])
            times.append(entry.get("t_ns"))
        return cls(lines, times)


def _clean_text(text):
    """Strip ANSI/CSI sequences and the trailing CR, keep the visible line."""
    return re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", text).rstrip("\r")


def _first_marker(transcript):
    """Return phase -> (index, line, time_ns) for the first marker occurrence."""
    found = {}
    for index, raw in enumerate(transcript.lines):
        line = _clean_text(raw)
        for phase, pattern in MARKERS:
            if phase not in found and pattern.search(line):
                found[phase] = (index, line, transcript.times_ns[index])
                break
    return found


def _ordered_prefix(found):
    """Walk the fixed phase order, accepting only increasing serial indexes.

    A later phase whose first marker appears before the last accepted boundary is
    an ordering violation, not progress: the boot did not execute the phase in the
    product order, so it must not be counted as a completed step.
    """
    accepted = []
    out_of_order = []
    last_index = -1
    for phase in PHASES:
        if phase not in found:
            break
        index, line, time_ns = found[phase]
        if index <= last_index:
            out_of_order.append(
                {"phase": phase, "index": index, "line": line, "last_index": last_index}
            )
            break
        accepted.append((phase, index, line, time_ns))
        last_index = index
    # A marker for a phase beyond the break can still be the first observed line
    # (for example a fabricated prompt before the loader); it is out of order.
    for phase in PHASES[len(accepted) + len(out_of_order):]:
        if phase in found and found[phase][0] <= last_index:
            out_of_order.append(
                {
                    "phase": phase,
                    "index": found[phase][0],
                    "line": found[phase][1],
                    "last_index": last_index,
                }
            )
    return accepted, out_of_order


def _terminal_event(transcript, after_index):
    for index in range(after_index + 1, len(transcript.lines)):
        line = _clean_text(transcript.lines[index])
        if TERMINAL.search(line):
            return index, line, transcript.times_ns[index]
    return None


def _services(transcript):
    """Per-service start/ready rows; raw guest units, not converted."""
    started = {}
    up = {}
    timing = []
    for raw in transcript.lines:
        line = _clean_text(raw)
        match = SERVICE_STARTED.match(line)
        if match:
            started.setdefault(match.group(2), match.group(1))
            continue
        match = SERVICE_UP.search(line)
        if match:
            up.setdefault(match.group(1), line)
            continue
        match = SERVICE_TIMING.match(line)
        if match:
            fields = dict(TIMING_FIELD.findall(match.group(2)))
            timing.append({"name": match.group(1), "fields": fields})
    return {
        "started": {name: value for name, value in started.items()},
        "up": sorted(up),
        "timing": timing,
    }


def _ipc(transcript):
    """Bounded IPC stage counters, read-only; empty when the boot did not emit them."""
    reads = []
    calls = []
    sends = []
    pairs = []
    done = []
    exits = []
    last = None
    for raw in transcript.lines:
        line = _clean_text(raw)
        match = IPC_READ.match(line)
        if match:
            reads.append(
                {
                    "op": match.group(1),
                    "len": int(match.group(2)),
                    "capture": int(match.group(3)),
                    "new": int(match.group(4)),
                    "submit": int(match.group(5)),
                    "wait": int(match.group(6)),
                    "total": int(match.group(7)),
                }
            )
            last = {"stage": "rt-read", "line": line}
            continue
        match = IPC_CALL.match(line)
        if match:
            calls.append(
                {
                    "op": match.group(1),
                    "req": int(match.group(2)),
                    "resp": int(match.group(3)),
                    "capture": int(match.group(4)),
                    "new": int(match.group(5)),
                    "submit": int(match.group(6)),
                    "wait": int(match.group(7)),
                    "total": int(match.group(8)),
                }
            )
            last = {"stage": "rt-call", "line": line}
            continue
        match = IPC_SEND.match(line)
        if match:
            sends.append(
                {
                    "id": int(match.group(1)),
                    "status": int(match.group(2)),
                    "result": int(match.group(3)),
                    "total": int(match.group(4)),
                }
            )
            last = {"stage": "send", "line": line}
            continue
        match = CAPTURE_PAIR.match(line)
        if match:
            pairs.append(
                {
                    "id": int(match.group(1)),
                    "active": int(match.group(2)),
                    "peak": int(match.group(3)),
                }
            )
            last = {"stage": "capture-pair", "line": line}
            continue
        match = CAPTURE_DONE.match(line)
        if match:
            done.append(
                {
                    "id": int(match.group(1)),
                    "status": int(match.group(2)),
                    "result": int(match.group(3)),
                    "active": int(match.group(4)),
                    "peak": int(match.group(5)),
                    "acquires": int(match.group(6)),
                    "releases": int(match.group(7)),
                }
            )
            last = {"stage": "capture-done", "line": line}
            continue
        match = CAPTURE_EXIT.match(line)
        if match:
            exits.append({"captures": int(match.group(1))})
            last = {"stage": "capture-exit", "line": line}
    return {
        "reads": reads,
        "calls": calls,
        "sends": sends,
        "capture_pairs": pairs,
        "capture_done": done,
        "capture_exit": exits,
        "last": last,
    }


def _correlation(transcript):
    pids = []
    tids = []
    for raw in transcript.lines:
        line = _clean_text(raw)
        match = PROCESS_START.match(line)
        if match:
            pids.append({"command": match.group(1)})
            continue
        match = PROCESS_ENTRY.match(line)
        if match:
            pids.append({"command": match.group(1), "entry": match.group(2)})
            continue
        for tid in DTRACE_TID.findall(line):
            if tid not in tids:
                tids.append(tid)
    return {"processes": pids, "tids": tids}


def _gap_list(ipc, services, correlation, lines):
    present = {
        "ipc-router-stage": bool(ipc["reads"] or ipc["calls"] or ipc["sends"]),
        "capture-slot-pool": bool(
            ipc["capture_pairs"] or ipc["capture_done"] or ipc["capture_exit"]
        ),
        "service-timing": bool(services["timing"]),
        "sched-pagefault": any("pagefault" in line or "fault:" in line for line in lines),
        "kstat": any(line.startswith("kstat") for line in lines),
        "k449-metrics": any(K449.match(line) for line in lines),
        "dtrace-syscall": any("syscall=" in line and "probe=" in line for line in lines),
    }
    gaps = []
    for key, path in COUNTER_SOURCES:
        if not present[key]:
            gaps.append({"counter": key, "source": path})
    if not correlation["tids"]:
        gaps.append(
            {
                "counter": "thread-id-correlation",
                "source": "kernel/src/process/status.rs; no tid= line in this boot",
            }
        )
    return gaps


def _times_available(accepted):
    return all(item[3] is not None for item in accepted)


def _cost_table(accepted, end_time_ns, boot_ok):
    """Exclusive phase intervals; each serial boundary is used exactly once."""
    if not _times_available(accepted):
        return None, "the transcript carries no host monotonic timestamps"
    rows = []
    previous_time = None
    previous_phase = None
    for phase, _index, _line, time_ns in accepted:
        if previous_time is not None:
            rows.append(
                {
                    "phase": previous_phase,
                    "class": PHASE_CLASS[previous_phase],
                    "duration_ns": time_ns - previous_time,
                }
            )
        previous_time = time_ns
        previous_phase = phase
    # The last accepted phase is attributed up to the end of the capture when the
    # boot is still incomplete: that interval is the first missing step's cost.
    if previous_time is not None and end_time_ns is not None:
        rows.append(
            {
                "phase": previous_phase,
                "class": PHASE_CLASS[previous_phase]
                if boot_ok
                else "blocked syscall/IPC",
                "duration_ns": max(0, end_time_ns - previous_time),
            }
        )
    return rows, None


def attribute(transcript):
    """Return the full attribution for one transcript."""
    found = _first_marker(transcript)
    accepted, out_of_order = _ordered_prefix(found)
    last_phase = accepted[-1][0] if accepted else None
    last_index = accepted[-1][1] if accepted else -1
    terminal = _terminal_event(transcript, last_index)

    boot_ok = last_phase == "prompt" and not out_of_order and terminal is None
    missing_index = len(accepted)
    first_missing = PHASES[missing_index] if missing_index < len(PHASES) else None
    if terminal is not None and not boot_ok:
        first_missing_reason = "terminal event: %s" % terminal[1]
    elif out_of_order:
        first_missing_reason = "phase marker out of order: %s" % out_of_order[0]["line"]
    elif first_missing is not None:
        first_missing_reason = "%s not observed" % PHASE_OPERATION[first_missing]
    else:
        first_missing_reason = "none"

    if last_phase is not None:
        last_completed = {
            "phase": last_phase,
            "operation": PHASE_OPERATION[last_phase],
            "line": accepted[-1][2],
            "index": last_index,
            "time_ns": accepted[-1][3],
        }
    else:
        last_completed = {
            "phase": None,
            "operation": "no phase marker observed",
            "line": None,
            "index": -1,
            "time_ns": None,
        }

    services = _services(transcript)
    ipc = _ipc(transcript)
    correlation = _correlation(transcript)
    end_time_ns = transcript.times_ns[-1] if transcript.times_ns else None
    if end_time_ns is None:
        # Fall back to the last guest epoch stamp, when the transcript has one.
        for raw in reversed(transcript.lines):
            match = GUEST_STAMP.match(_clean_text(raw))
            if match:
                end_time_ns = int(float(match.group(1)) * 1_000_000_000)
                break
    costs, costs_gap = _cost_table(accepted, end_time_ns, boot_ok)
    phases = [
        {
            "phase": phase,
            "operation": PHASE_OPERATION[phase],
            "line": line,
            "index": index,
            "time_ns": time_ns,
        }
        for phase, index, line, time_ns in accepted
    ]
    return {
        "boot": "PASS" if boot_ok else "FAIL",
        "last_completed": last_completed,
        "first_missing": {
            "phase": first_missing if terminal is None else None,
            "reason": first_missing_reason,
            "terminal_line": terminal[1] if terminal is not None else None,
        },
        "phases": phases,
        "out_of_order": out_of_order,
        "costs": costs,
        "costs_gap": costs_gap,
        "services": services,
        "ipc": ipc,
        "correlation": correlation,
        "counter_gaps": _gap_list(ipc, services, correlation, transcript.lines),
        "line_count": len(transcript.lines),
    }


def _load(path):
    with open(path, "r", encoding="utf-8", errors="replace") as handle:
        text = handle.read()
    if path.endswith(".jsonl"):
        return Transcript.from_jsonl(text)
    return Transcript.from_serial(text)


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--transcript", help="JSONL transcript with host timestamps")
    source.add_argument("--serial", help="plain serial transcript")
    parser.add_argument("--json", action="store_true", help="print the full JSON object")
    args = parser.parse_args(argv)
    path = args.transcript or args.serial
    result = attribute(_load(path))
    if args.json:
        print(json.dumps(result, indent=2, sort_keys=True))
    else:
        last = result["last_completed"]
        print("boot=%s" % result["boot"])
        print("last_completed_phase=%s" % (last["phase"] or "none"))
        print("last_completed_operation=%s" % last["operation"])
        print("first_missing=%s" % result["first_missing"]["reason"])
        print("line_count=%d" % result["line_count"])
        print("counter_gaps=%s" % ",".join(gap["counter"] for gap in result["counter_gaps"]))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
