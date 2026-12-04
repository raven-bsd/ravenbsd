#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""S795 post-merge x86 boot-cell evidence verifier.

Reads the two x86_64 cells written by the merged S85i runner and refuses an
incomplete bundle: exact summary columns, five runs per cell, a nonempty serial
log per run, image and firmware fingerprints, a login marker and brush prompt on
every clean run, and the stage reached by every failed run.  With `--baseline-dir`
it compares the measured medians with the S85i-X86 disk-first sample using the
matching stage names (`kernel_ms` vs `kernel`, `boot_ms` vs `login_abs`,
`complete_ms` vs `total`).

Exit codes: 0 the bundle is complete; 1 incomplete evidence; 2 usage.
"""

import argparse
import json
import pathlib
import re
import sys

CELLS = ("x86_64-kvm", "x86_64-tcg")
RUNS = 5
COLUMNS = ("run", "boot_ms", "complete_ms", "kernel_ms", "startup_ms", "exit", "log")
METRICS = ("boot_ms", "complete_ms", "kernel_ms", "startup_ms")
MARKERS = (
    ("loader", "loader: RavenBSD loader 0.1 ("),
    ("kernel", "RavenBSD kernel 0.1 ("),
    ("login", "login:"),
    ("password", "Password:"),
    ("prompt", "raven# "),
)
BASELINE_CELLS = {
    "x86_64-kvm": "kvm-disk-first",
    "x86_64-tcg": "tcg-disk-first",
}
BASELINE_STAGES = {
    "kernel_ms": "kernel",
    "boot_ms": "login_abs",
    "complete_ms": "total",
}
HASH = re.compile(r"[0-9a-f]{64}")


class PrepError(Exception):
    """The evidence bundle violates the S795 contract."""


def statistics(values):
    """Return (min, median, max) for a nonempty integer series."""
    if not values:
        raise ValueError("no measurements")
    ordered = sorted(values)
    count = len(ordered)
    if count % 2:
        median = ordered[count // 2]
    else:
        median = (ordered[count // 2 - 1] + ordered[count // 2]) // 2
    return ordered[0], median, ordered[-1]


def parse_summary(path):
    """Return the five run rows of one cell summary."""
    try:
        lines = path.read_text(encoding="utf-8").splitlines()
    except OSError as error:
        raise PrepError(f"cannot read {path}: {error}") from error
    if not lines:
        raise PrepError(f"{path}: empty summary")
    header = tuple(lines[0].split("\t"))
    if header != COLUMNS:
        raise PrepError(f"{path}: header {header} is not {COLUMNS}")
    rows = []
    for line in lines[1:]:
        if not line.strip():
            continue
        fields = line.split("\t")
        if len(fields) != len(COLUMNS):
            raise PrepError(f"{path}: row has {len(fields)} fields, expected {len(COLUMNS)}")
        row = {"log": fields[6]}
        try:
            row["run"] = int(fields[0])
            row["exit"] = int(fields[5])
        except ValueError as error:
            raise PrepError(f"{path}: non-integer run/exit in {line!r}") from error
        for index, metric in enumerate(METRICS, start=1):
            value = fields[index]
            try:
                row[metric] = int(value) if value else None
            except ValueError as error:
                raise PrepError(f"{path}: non-integer {metric} in {line!r}") from error
        rows.append(row)
    found = [row["run"] for row in rows]
    if found != list(range(1, RUNS + 1)):
        raise PrepError(f"{path}: expected five runs 1..{RUNS}, found {found}")
    return rows


def parse_artifacts(path):
    """Return the fingerprint rows of one cell artifacts file."""
    try:
        lines = [line for line in path.read_text(encoding="utf-8").splitlines() if line]
    except OSError as error:
        raise PrepError(f"cannot read {path}: {error}") from error
    entries = []
    for line in lines:
        fields = line.split("\t")
        if len(fields) != 2 or not HASH.fullmatch(fields[0]) or not fields[1]:
            raise PrepError(f"{path}: malformed fingerprint row {line!r}")
        entries.append(fields[1])
    if not any(entry.endswith("x86_64-release.img") for entry in entries):
        raise PrepError(f"{path}: no release image fingerprint")
    if not any("OVMF_CODE" in entry for entry in entries):
        raise PrepError(f"{path}: no OVMF firmware fingerprint")
    return entries


def last_stage(serial):
    """Return the furthest boot stage visible in one serial transcript."""
    stage = "start"
    for name, marker in MARKERS:
        if marker in serial:
            stage = name
    return stage


def verify_cell(root, cell):
    """Verify one cell directory and return its rows, statistics and failures."""
    cell_dir = root / cell
    if not cell_dir.is_dir():
        raise PrepError(f"{cell_dir}: cell directory missing")
    rows = parse_summary(cell_dir / "summary.tsv")
    artifacts = parse_artifacts(cell_dir / "artifacts.tsv")
    failures = []
    values = {metric: [] for metric in METRICS}
    for row in rows:
        log = pathlib.Path(row["log"])
        if not log.is_absolute():
            log = cell_dir / log
        if not log.is_file() or log.stat().st_size == 0:
            raise PrepError(f"{log}: serial log missing or empty (run {row['run']})")
        serial = log.read_text(encoding="utf-8", errors="replace")
        stage = last_stage(serial)
        if row["exit"] == 0:
            if "login:" not in serial:
                raise PrepError(f"{log}: run {row['run']} has no login marker")
            if "raven# " not in serial:
                raise PrepError(f"{log}: run {row['run']} has no brush prompt")
            for metric in METRICS:
                if row[metric] is None:
                    raise PrepError(f"{log}: run {row['run']} has no {metric}")
        else:
            failures.append(
                {"run": row["run"], "exit": row["exit"], "stage": stage, "log": log}
            )
        for metric in METRICS:
            if row[metric] is not None:
                values[metric].append(row[metric])
    stats = {
        metric: statistics(values[metric]) if values[metric] else None
        for metric in METRICS
    }
    return {
        "cell": cell,
        "rows": rows,
        "clean": len(rows) - len(failures),
        "failures": failures,
        "artifacts": artifacts,
        "stats": stats,
        "measured": {metric: len(values[metric]) for metric in METRICS},
    }


def load_baseline(base_dir, cell):
    """Return the S85i-X86 stage medians for one cell."""
    path = base_dir / BASELINE_CELLS[cell] / "summary.json"
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        raise PrepError(f"cannot read baseline {path}: {error}") from error
    stages = document.get("stages")
    if not isinstance(stages, dict):
        raise PrepError(f"{path}: no stages object")
    for key in BASELINE_STAGES.values():
        if key not in stages:
            raise PrepError(f"{path}: no {key} stage")
    return stages


def compare_cell(result, baseline):
    """Return the like-for-like median comparison lines for one cell."""
    cell = result["cell"]
    lines = []
    for metric in ("kernel_ms", "boot_ms", "complete_ms"):
        baseline_ms = int(round(float(baseline[BASELINE_STAGES[metric]])))
        stats = result["stats"][metric]
        if stats is None:
            lines.append(
                f"prep: compare cell={cell} metric={metric} "
                f"current_ms=none baseline_ms={baseline_ms}"
            )
            continue
        median = stats[1]
        lines.append(
            f"prep: compare cell={cell} metric={metric} current_ms={median} "
            f"baseline_ms={baseline_ms} delta_ms={median - baseline_ms:+d}"
        )
    return lines


def main(argv):
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", required=True, help="cell evidence directory")
    parser.add_argument("--baseline-dir", help="S85i-X86 evidence directory to compare")
    args = parser.parse_args(argv)
    root = pathlib.Path(args.root)
    try:
        results = [verify_cell(root, cell) for cell in CELLS]
        baselines = {}
        if args.baseline_dir:
            base = pathlib.Path(args.baseline_dir)
            baselines = {cell: load_baseline(base, cell) for cell in CELLS}
    except PrepError as error:
        print(f"prep: FAIL: {error}", file=sys.stderr)
        return 1
    for result in results:
        print(
            f"prep: cell={result['cell']} runs={len(result['rows'])} "
            f"clean={result['clean']} failed={len(result['failures'])} "
            f"artifacts={len(result['artifacts'])}"
        )
        for failure in result["failures"]:
            print(
                f"prep: run={failure['run']} exit={failure['exit']} "
                f"stage={failure['stage']} log={failure['log']}"
            )
        for metric in METRICS:
            stats = result["stats"][metric]
            if stats is None:
                print(
                    f"prep: {result['cell']} {metric} min=none median=none max=none "
                    f"measured=0"
                )
            else:
                print(
                    f"prep: {result['cell']} {metric} min={stats[0]} "
                    f"median={stats[1]} max={stats[2]} measured={result['measured'][metric]}"
                )
    for result in results:
        if result["cell"] in baselines:
            for line in compare_cell(result, baselines[result["cell"]]):
                print(line)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
