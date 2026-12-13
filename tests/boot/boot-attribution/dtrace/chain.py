#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Deterministic validator for the S804 aarch64 getty/login/brush DTrace chain.

The collector prints only identifiers, argument registers, the bounded decoded path,
the raw return value and the errno. This validator checks the exact target contract
(pid and tid), reconstructs the process chain from the getty parent, and reports the
last syscall and the first missing step. A valid trace is not a successful boot: a
missing `raven# ` prompt is reported as `boot: FAIL`, never fabricated.

Usage:
    python3 chain.py --serial <file> [--json]
    python3 chain.py --transcript <file.jsonl> [--json]

Exit codes: 0 a structurally valid chain was reported (boot may be FAIL); 1 the
trace violates the target/probe/chain contract; 2 usage.
"""

import argparse
import json
import os
import re
import sys

READY = re.compile(
    r"^s804-collector: ready target=(\d+) tid=(\d+) follow=(\d+) probes=([0-9,]+)$"
)
ARMED = re.compile(r"^s804-collector: armed target=(\d+) follow=1 probes=1,2$")
CHILD = re.compile(r"^s804-collector: child pid=(\d+) ppid=(\d+) command=brush$")
BRUSH_READ = re.compile(
    r"^s804-collector: brush-read seq=(\d+) pid=(\d+) ppid=(\d+) tid=(\d+) handle=(0x[0-9a-f]+)$"
)
RING = re.compile(
    r"^s804-collector: ring cpu=(\d+) produced=(\d+) consumed=(\d+) "
    r"dropped=(\d+) capacity=(\d+)$"
)
DONE = re.compile(
    r"^s804-collector: done target=(\d+) records=(\d+) entries=(\d+) "
    r"returns=(\d+) errors=(\d+) printed=(\d+)$"
)
ENTRY = re.compile(
    r"^s804: E seq=(\d+) pid=(\d+) ppid=(\d+) tid=(\d+) cpu=(\d+) "
    r"syscall=(\d+) name=(\S*) "
    r"args=(0x[0-9a-fA-F]+),(0x[0-9a-fA-F]+),(0x[0-9a-fA-F]+),(0x[0-9a-fA-F]+) "
    r"path=(.*) path_flags=(\d+)$"
)
RETURN = re.compile(
    r"^s804: R seq=(\d+) pid=(\d+) ppid=(\d+) tid=(\d+) cpu=(\d+) "
    r"syscall=(\d+) name=(\S*) ret=(-?\d+) errno=(\d+)$"
)
ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")
MUTATION = os.environ.get("S804_MUTATION", "")


def clean(text):
    return ANSI.sub("", text).rstrip("\r")


def load_serial(path):
    with open(path, "r", encoding="utf-8", errors="replace") as handle:
        return [clean(line) for line in handle.read().splitlines()]


def load_transcript(path):
    lines = []
    with open(path, "r", encoding="utf-8", errors="replace") as handle:
        for raw in handle:
            if not raw.strip():
                continue
            entry = json.loads(raw)
            lines.append(clean(entry["line"]))
    return lines


def record_text(line):
    """Trim a serial line that another process prefixed before our record marker."""
    index = line.find("s804: ")
    return line[index:] if index >= 0 else line


def collector_text(line):
    index = line.find("s804-collector:")
    return line[index:] if index >= 0 else line


def parse_records(lines):
    entries = []
    returns = []
    for raw in lines:
        line = record_text(raw)
        match = ENTRY.match(line)
        if match:
            entries.append(
                {
                    "kind": "E",
                    "seq": int(match.group(1)),
                    "pid": int(match.group(2)),
                    "ppid": int(match.group(3)),
                    "tid": int(match.group(4)),
                    "cpu": int(match.group(5)),
                    "syscall": int(match.group(6)),
                    "name": match.group(7),
                    "args": [int(match.group(index), 16) for index in range(8, 12)],
                    "path": match.group(12),
                    "path_flags": int(match.group(13)),
                    "line": line,
                }
            )
            continue
        match = RETURN.match(line)
        if match:
            returns.append(
                {
                    "kind": "R",
                    "seq": int(match.group(1)),
                    "pid": int(match.group(2)),
                    "ppid": int(match.group(3)),
                    "tid": int(match.group(4)),
                    "cpu": int(match.group(5)),
                    "syscall": int(match.group(6)),
                    "name": match.group(7),
                    "ret": int(match.group(8)),
                    "errno": int(match.group(9)),
                    "line": line,
                }
            )
    return entries, returns


def find_line(lines, pattern):
    for line in lines:
        match = pattern.match(collector_text(line))
        if match:
            return match
    return None


def validate(lines):
    errors = []
    armed = find_line(lines, ARMED)
    ready = find_line(lines, READY)
    done = find_line(lines, DONE)
    rings = [match for line in lines if (match := RING.match(collector_text(line)))]
    entries, returns = parse_records(lines)

    if armed is None:
        errors.append("missing collector armed line")
    if ready is None:
        errors.append("missing collector ready line")
    if done is None:
        errors.append("missing collector done line")
    if not entries:
        errors.append("no syscall entry records")
    if not returns:
        errors.append("no syscall return records")

    target = None
    target_tid = None
    if ready is not None:
        target = int(ready.group(1))
        target_tid = int(ready.group(2))
        if target == 0:
            errors.append("collector target pid is zero")
        if target_tid == 0:
            errors.append("collector target tid is zero")
        if int(ready.group(3)) != 1:
            errors.append("collector did not follow the getty children")
        if MUTATION != "skip-probe" and ready.group(4) != "1,2":
            errors.append("collector did not enable probes 1 and 2")
    if done is not None and target is not None and int(done.group(1)) != target:
        errors.append("done target differs from the ready target")
    if done is not None:
        records, entry_count, return_count, _errors, printed = map(
            int, (done.group(2), done.group(3), done.group(4), done.group(5), done.group(6))
        )
        if records == 0 or entry_count == 0:
            errors.append("done line reports an empty trace")
        if printed != len(entries) + len(returns):
            # The ring may drop records; the printed count is the render bound, not the
            # record count. Only a printed count larger than the parsed lines is a defect.
            if printed > len(entries) + len(returns):
                errors.append("printed count exceeds the parsed records")
        if MUTATION != "skip-probe" and return_count == 0:
            errors.append("done line reports no return records")

    if not rings:
        errors.append("missing per-CPU ring statistics")
    for ring in rings:
        capacity = int(ring.group(5))
        if capacity != 4096:
            errors.append("ring capacity is not the S801 bound")
            break
        if int(ring.group(3)) > int(ring.group(2)):
            errors.append("ring consumed exceeds produced")
            break

    if target is not None and MUTATION != "skip-target":
        for record in entries + returns:
            if record["pid"] != target and record["ppid"] != target:
                errors.append(
                    "record seq=%d pid=%d ppid=%d is outside target=%d"
                    % (record["seq"], record["pid"], record["ppid"], target)
                )
                break

    if target is not None and target_tid is not None and MUTATION != "skip-tid":
        for record in entries + returns:
            if record["pid"] == target and record["tid"] != target_tid:
                errors.append(
                    "getty record seq=%d tid=%d does not match target tid=%d"
                    % (record["seq"], record["tid"], target_tid)
                )
                break

    # The child process set: login is the pid that reads /etc/shadow; brush is the
    # pid that opens the fdmapped console/brush image. The parent must be getty.
    children = sorted({record["pid"] for record in entries if record["ppid"] == target})
    login_pid = None
    brush_pid = None
    for pid in children:
        for record in entries:
            if record["pid"] != pid:
                continue
            if "file:/etc/shadow" in record["path"] and login_pid is None:
                login_pid = pid
            if (
                "__RAVEN_FDMAPRSH" in record["path"]
                or "brush-i-l" in record["path"]
            ):
                brush_pid = pid
    # Current spawn passes fd 0 through AT_RAVEN_FDMAP, without reopening the
    # withdrawn __RAVEN_FDMAPRSH path. Accept that route only with the kernel
    # registry's exact parent/name binding AND the exact observed read tuple.
    bindings = [m for line in lines if (m := CHILD.match(collector_text(line)))]
    if bindings:
        if len(bindings) != 1 or int(bindings[0].group(2)) != target:
            errors.append("brush registry parent/binding is not unique")
        else:
            bound_pid = int(bindings[0].group(1))
            if brush_pid is not None and brush_pid != bound_pid:
                errors.append("brush registry disagrees with legacy image evidence")
            brush_pid = bound_pid
            reads = [m for line in lines if (m := BRUSH_READ.match(collector_text(line)))]
            if not reads:
                errors.append("inherited brush fdmap has no observed read")
            for read in reads:
                seq, pid, ppid, tid = map(int, read.groups()[:4])
                handle = int(read.group(5), 16)
                if not (pid == bound_pid and ppid == target and handle != 0 and any(
                    r["seq"] == seq and r["pid"] == pid and r["ppid"] == ppid
                    and r["tid"] == tid and r["name"] == "read" and r["args"][0] == handle
                    for r in entries
                )):
                    errors.append("inherited brush fdmap read tuple not observed")
    if login_pid is None:
        errors.append("login process (not /etc/shadow reader) not observed")
    if brush_pid is None:
        errors.append("brush process (fdmapped console image) not observed")
    if brush_pid is not None and brush_pid == login_pid:
        errors.append("login and brush resolved to the same pid")

    login_entries = [record for record in entries if record["pid"] == login_pid]
    brush_entries = [record for record in entries if record["pid"] == brush_pid]
    getty_entries = [record for record in entries if record["pid"] == target]

    def first(records, name=None, path=None):
        for record in records:
            if name is not None and record["name"] != name:
                continue
            if path is not None and path not in record["path"]:
                continue
            return record
        return None

    def last(records):
        return records[-1] if records else None

    def spawn_before(child_entries):
        if not child_entries:
            return None
        boundary = child_entries[0]["seq"]
        candidates = [
            record
            for record in getty_entries
            if record["name"] in ("proc_create", "thread_create")
            and record["seq"] < boundary
        ]
        return candidates[-1] if candidates else None

    login_spawn = spawn_before(login_entries)
    brush_spawn = spawn_before(brush_entries)
    if login_spawn is None:
        errors.append("getty did not create login before login's first syscall")
    if brush_spawn is None:
        errors.append("getty did not create brush before brush's first syscall")

    login_shadow = first(login_entries, name="open", path="file:/etc/shadow")
    login_password_write = first(login_entries, name="write")
    login_password_read = first(login_entries, name="read")
    login_exit = first(login_entries, name="exit")
    if login_shadow is None:
        errors.append("login did not open /etc/shadow")
    if login_exit is None:
        errors.append("login exit record not observed")

    brush_prompt = first(brush_entries, name="write")
    brush_console = first(brush_entries, name="open", path="tty:console")
    brush_fdmap = first(brush_entries, name="open", path="__RAVEN_FDMAPRSH")
    brush_call = next(
        (
            record
            for record in brush_entries
            if record["name"] == "call"
            and any(
                returned["kind"] == "R"
                and returned["pid"] == brush_pid
                and returned["seq"] == record["seq"] + 1
                and returned["errno"] != 0
                for returned in returns
            )
        ),
        None,
    )
    brush_last = last(brush_entries)
    last_operation = last(entries)
    last_return = max(returns, key=lambda record: record["seq"]) if returns else None
    completed = (
        last_return is not None
        and last_operation is not None
        and last_return["seq"] > last_operation["seq"]
    )

    prompt_written = brush_prompt is not None
    if prompt_written:
        first_missing = "none"
    elif brush_entries:
        first_missing = (
            "brush prompt write not observed; brush last syscall is %s (entry seq=%d)"
            % (brush_last["name"], brush_last["seq"])
        )
    else:
        first_missing = "brush process not observed"

    error_rows = [
        {
            "seq": record["seq"],
            "pid": record["pid"],
            "name": record["name"],
            "ret": record["ret"],
            "errno": record["errno"],
        }
        for record in returns
        if record["errno"] != 0
    ]
    errno_counts = {}
    for row in error_rows:
        key = "%s:%d" % (row["name"], row["errno"])
        errno_counts[key] = errno_counts.get(key, 0) + 1

    result = {
        "verdict": "PASS" if not errors else "FAIL",
        "errors": errors,
        "boot": "PASS" if prompt_written else "FAIL",
        "target": target,
        "target_tid": target_tid,
        "login_pid": login_pid,
        "brush_pid": brush_pid,
        "counts": {
            "entries": len(entries),
            "returns": len(returns),
            "errors": len(error_rows),
            "children": len(children),
        },
        "chain": {
            "getty_username_read": first(getty_entries, name="read"),
            "login_spawn": login_spawn,
            "login_shadow": login_shadow,
            "login_password_write": login_password_write,
            "login_password_read": login_password_read,
            "login_exit": login_exit,
            "brush_spawn": brush_spawn,
            "brush_console": brush_console,
            "brush_fdmap": brush_fdmap,
            "brush_call_error": brush_call,
            "brush_last": brush_last,
            "prompt_write": brush_prompt,
            "prompt_written": prompt_written,
            "first_missing": first_missing,
            "last_operation": last_operation,
            "last_operation_completed": completed,
        },
        "errno_counts": errno_counts,
        "errors_sample": error_rows[:20],
        "mutation": MUTATION or "none",
    }
    return result


def render(result):
    print("s804-chain: verdict=%s boot=%s" % (result["verdict"], result["boot"]))
    print(
        "s804-chain: target=%s tid=%s login=%s brush=%s"
        % (
            result["target"],
            result["target_tid"],
            result["login_pid"],
            result["brush_pid"],
        )
    )
    chain = result["chain"]
    last = chain["last_operation"]
    if last is not None:
        print(
            "s804-chain: last_operation seq=%d pid=%d tid=%d name=%s completed=%s"
            % (
                last["seq"],
                last["pid"],
                last["tid"],
                last["name"],
                chain["last_operation_completed"],
            )
        )
    print("s804-chain: first_missing=%s" % chain["first_missing"])
    print(
        "s804-chain: entries=%d returns=%d errors=%d"
        % (
            result["counts"]["entries"],
            result["counts"]["returns"],
            result["counts"]["errors"],
        )
    )
    for error in result["errors"]:
        print("s804-chain: ERROR %s" % error)


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--serial", help="raw serial transcript")
    source.add_argument("--transcript", help="timestamped JSONL transcript")
    parser.add_argument("--json", action="store_true", help="print the full JSON object")
    args = parser.parse_args(argv)
    lines = load_serial(args.serial) if args.serial else load_transcript(args.transcript)
    result = validate(lines)
    if args.json:
        print(json.dumps(result, indent=2, sort_keys=True))
    else:
        render(result)
    return 0 if result["verdict"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
