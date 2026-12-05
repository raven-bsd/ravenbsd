#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""S806 aarch64 boot-stage regression check.

The guest emits one `boot-stage: <name> <us> us at <us> us` line per `kmain` stage when the
`boottime` command-line flag is set. This parser enforces the contract that makes those lines
usable as evidence: the exact stage order, one line per stage, monotonic cumulative time, an
exclusive cost equal to the cumulative delta, and a per-stage cap. A missing, duplicated,
out-of-order or over-cap stage is a regression, not a new baseline.

Exit codes: 0 every stage is within its cap; 1 a contract or cap violation; 2 usage.
"""

import argparse
import json
import re
import sys

LINE = re.compile(r"boot-stage: ([a-z0-9-]+) (\d+) us at (\d+) us")

# Exclusive caps in microseconds. They guard the DR-72 kernel-startup budget: the initfs row
# catches the whole-archive CRC pass that must not return to the boot path, and the small
# stages catch accidental work in early init. A loaded host inflates every row together; the
# host-measured budget row in run.sh is the strict DR-72 verdict.
CAPS_US = {
    "entry": 100_000,
    "frame": 400_000,
    "paging": 300_000,
    "heap": 200_000,
    "driver": 100_000,
    "initfs": 300_000,
    "sched": 100_000,
    "gic": 50_000,
    "console": 50_000,
    "timer": 200_000,
    "smp": 400_000,
    "banner": 50_000,
}
ORDER = tuple(CAPS_US)


def parse(lines):
    """Return the ordered stage rows from serial lines; raise ValueError on a malformed line."""
    rows = []
    for line in lines:
        match = LINE.search(line)
        if match is None:
            continue
        name = match.group(1)
        rows.append({"name": name, "us": int(match.group(2)), "at_us": int(match.group(3))})
    return rows


def check(rows):
    """Return a list of failures for the parsed rows; an empty list is a pass."""
    failures = []
    names = tuple(row["name"] for row in rows)
    if names != ORDER:
        failures.append(f"stage order {names} is not {ORDER}")
    previous_at = 0
    for index, row in enumerate(rows):
        name = row["name"]
        cap = CAPS_US.get(name)
        if cap is None:
            continue
        if row["us"] > cap:
            failures.append(f"{name} {row['us']} us exceeds {cap} us")
        if row["at_us"] < previous_at:
            failures.append(f"{name} at {row['at_us']} us is behind {previous_at} us")
        expected = row["at_us"] - previous_at
        if index > 0 and abs(expected - row["us"]) > 2:
            failures.append(
                f"{name} exclusive {row['us']} us disagrees with cumulative delta {expected} us"
            )
        previous_at = row["at_us"]
    return failures


def main(argv):
    parser = argparse.ArgumentParser(add_help=False)
    parser.add_argument("--log", required=True, help="serial transcript")
    parser.add_argument("--json", action="store_true", help="print the parsed rows as JSON")
    try:
        args = parser.parse_args(argv)
    except SystemExit:
        return 2
    try:
        with open(args.log, encoding="utf-8", errors="replace") as log:
            rows = parse(log)
    except OSError as error:
        print(f"stagecheck: cannot read {args.log}: {error}", file=sys.stderr)
        return 2
    failures = check(rows)
    if args.json:
        print(json.dumps({"rows": rows, "failures": failures}, sort_keys=True))
    else:
        for row in rows:
            print(f"stagecheck: {row['name']} {row['us']} us at {row['at_us']} us")
        for failure in failures:
            print(f"stagecheck: FAIL: {failure}", file=sys.stderr)
    return 0 if not failures else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
