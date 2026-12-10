#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""Audit one proc-rlimit qtest result against the CPU-limit guest contract.

The qtest harness already reports `pass`, but a row can be x86-only or a serial can come from
another build. This verifier rejects both: it requires the selected architecture, every
CPU-limit assertion in the matched set, every contract line in the serial, and the clean
candidate build id in the kernel banner.
"""

import argparse
import json
import sys
from pathlib import Path

REQUIRED_MATCHED = [
    r"^proc-rlimit: cpu-only soft=1 hard=1$",
    r"^proc-rlimit: root defaults=1 cpu=1 nofile=1 infinity=1 reset=1 invalid=1$",
    r"^proc-rlimit: user raise-cpu=1 raise-nofile=1 soft=1 clamp=1 invalid=1 infinity=1$",
    r"^proc-rlimit: fork inherit=1$",
    r"^proc-rlimit: ok$",
    r"^proc-rlimit: exec-inherit=1 nofile-emfile=1 open-fds=1024 soft=1024$",
    r"^init exited \(0\)$",
]

REQUIRED_SERIAL = [
    "proc-rlimit: cpu-only soft=1 hard=1",
    "proc-rlimit: root defaults=1 cpu=1 nofile=1 infinity=1 reset=1 invalid=1",
    "proc-rlimit: user raise-cpu=1 raise-nofile=1 soft=1 clamp=1 invalid=1 infinity=1",
    "proc-rlimit: fork inherit=1",
    "proc-rlimit: ok",
    "proc-rlimit: exec-inherit=1 nofile-emfile=1 open-fds=1024 soft=1024",
    "init exited (0)",
]


def check(directory: Path, arch: str, candidate: str) -> list[str]:
    failures = []
    try:
        data = json.loads((directory / "proc-rlimit.json").read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        return [f"cannot read proc-rlimit.json: {error}"]
    try:
        serial = (directory / "proc-rlimit.log").read_text(encoding="utf-8").splitlines()
    except OSError as error:
        return [f"cannot read proc-rlimit.log: {error}"]

    if data.get("case") != "proc-rlimit":
        failures.append(f"case is {data.get('case')!r}, expected 'proc-rlimit'")
    if data.get("arch") != arch:
        failures.append(f"arch is {data.get('arch')!r}, expected {arch!r}")
    if data.get("result") != "pass":
        failures.append(f"result is {data.get('result')!r}, expected 'pass'")
    if data.get("exit_status") != 33:
        failures.append(f"exit_status is {data.get('exit_status')!r}, expected 33")
    if data.get("unmatched"):
        failures.append(f"unmatched expectations: {data['unmatched']}")
    if data.get("forbidden_hits"):
        failures.append(f"forbidden serial lines: {data['forbidden_hits']}")

    matched = set(data.get("matched") or [])
    for pattern in REQUIRED_MATCHED:
        if pattern not in matched:
            failures.append(f"missing matched assertion: {pattern}")
    for line in REQUIRED_SERIAL:
        if line not in serial:
            failures.append(f"serial is missing: {line}")

    short = candidate[:9]
    banner = f"RavenBSD kernel 0.1 ({arch}) {short} "
    if not any(line.startswith(banner) and "-dirty" not in line for line in serial):
        failures.append(f"serial has no clean candidate banner {banner!r}")
    return failures


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--dir", required=True, type=Path)
    parser.add_argument("--arch", required=True)
    parser.add_argument("--candidate", required=True)
    args = parser.parse_args()

    failures = check(args.dir, args.arch, args.candidate)
    if failures:
        for failure in failures:
            print(f"verify-proc-rlimit: {failure}", file=sys.stderr)
        return 1
    print(f"verify-proc-rlimit: PASS arch={args.arch} candidate={args.candidate}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
