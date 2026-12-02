#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Collect the RC1 installed smoke rows from per-suite results.json files.

Usage: collect.py OUT_DIR
Writes OUT_DIR/rows.tsv and prints the rows. Exits 0 only when every package/test row is
`pass`; any `fail` or `error` row is reported with its exact exit and output tail.
"""

import json
import sys
from pathlib import Path


def main(argv):
    if len(argv) != 2:
        print("usage: collect.py OUT_DIR", file=sys.stderr)
        return 2
    out = Path(argv[1])
    rows = []
    for path in sorted(out.glob("*/results.json")):
        suite = path.parent.name
        try:
            document = json.loads(path.read_text())
        except (OSError, json.JSONDecodeError) as failure:
            rows.append((suite, "-", "-", "error", "-", f"results.json: {failure}"))
            continue
        for package in document.get("packages", []):
            for test in package.get("tests", []):
                rows.append(
                    (
                        suite,
                        package.get("name", "-"),
                        test.get("name", "-"),
                        test.get("status", "error"),
                        test.get("exit", "-"),
                        test.get("stdout_tail", "").strip() or test.get("stderr_tail", "").strip(),
                    )
                )
    lines = ["suite\tpackage\ttest\tstatus\texit\toutput"]
    failed = 0
    for suite, package, test, status, exit_code, output in rows:
        text = output.replace("\t", " ").replace("\n", "\\n")
        lines.append(f"{suite}\t{package}\t{test}\t{status}\t{exit_code}\t{text}")
        if status != "pass":
            failed += 1
    (out / "rows.tsv").write_text("\n".join(lines) + "\n")
    for line in lines:
        print(line)
    print(f"rc1-installed: rows={len(rows)} failed={failed}")
    return 0 if rows and failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
