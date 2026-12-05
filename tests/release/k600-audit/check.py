#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Deterministic audit of the K600 package ledger for the 0.1.0 100-app target.

The K600-FINAL matrix is one row per world package with a declared state. A row
is a real app only when it was built and its guest probe passed. Every other row
is built-only (built, no runnable guest artifact), deferred-guest (built, guest
probe failed), deferred-build (not built), a placeholder row (no frozen source)
or retired/out-of-target by owner direction. Deferred, placeholder and retired
rows never count toward the 100-app target.

The audit is deterministic: the same ledger bytes produce byte-identical
``audit.json`` and ``audit.tsv``. The exit status reports ledger integrity, not
the release verdict: 0 when the ledger is internally consistent (the real count
and shortfall are exact), 1 when a row is duplicated, ownerless, admits a
deferred/retired/placeholder row as a real app, or the summary disagrees with
the rows. The GO/NO-GO verdict is data in the audit, not the exit status.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys
from collections import Counter
from pathlib import Path

TICKET = "S867-K600-AUDIT"
TARGET = 100

REAL = "real"
BUILT_ONLY = "built-only"
DEFERRED_GUEST = "deferred-guest"
DEFERRED_BUILD = "deferred-build"
PLACEHOLDER = "placeholder"
RETIRED = "retired"

CLASSES = (REAL, BUILT_ONLY, DEFERRED_GUEST, DEFERRED_BUILD, PLACEHOLDER, RETIRED)

REQUIRED_FIELDS = (
    "n",
    "name",
    "build",
    "version",
    "first_run",
    "ledger",
    "ledger_owner",
    "matrix",
    "guest",
    "state",
    "owner",
    "reason",
    "test",
)

GUEST_VALUES = {"pass", "fail", "deferred-artifact", "not-selected"}
DECLARED_STATES = {"green", DEFERRED_GUEST, DEFERRED_BUILD}

PRODUCT_ROOT = Path(__file__).resolve().parents[3]
DEFAULT_RETIRED = Path(__file__).resolve().parent / "retired.json"
DEFAULT_OUT = "tickets/evidence/artifacts/S867-K600-AUDIT/k600-audit"


class LedgerError(Exception):
    """The ledger cannot be audited at all (bad input, not a ledger finding)."""


def _workspace_with_prjmgmt(start: Path) -> Path | None:
    for parent in (start, *start.parents):
        candidate = parent / "ravenbsd-prjmgmt"
        if candidate.is_dir():
            return candidate.resolve()
    return None


def management_root() -> Path:
    """RAVEN_MGMT_ROOT, else the nearest enclosing workspace with ravenbsd-prjmgmt.

    The canonical layout puts the management checkout next to the product
    checkout; a minion clone sits inside ``<workspace>/minions/<worker>/`` and is
    often reached through a symlinked workspace, so both the physical checkout
    ancestry and the shell's logical PWD ancestry are searched. A missing root
    is a hard error naming RAVEN_MGMT_ROOT, matching ``scripts/lib/mgmt.sh``.
    """
    raw = os.environ.get("RAVEN_MGMT_ROOT")
    if raw:
        return Path(raw).expanduser().resolve()
    starts = [PRODUCT_ROOT]
    logical = os.environ.get("PWD")
    if logical:
        starts.append(Path(logical))
    for start in starts:
        found = _workspace_with_prjmgmt(start)
        if found is not None:
            return found
    return (PRODUCT_ROOT.parent / "ravenbsd-prjmgmt").resolve()


def resolve_matrix(raw: str) -> Path:
    """Accept an existing path as given, else treat it as management-relative."""
    path = Path(raw).expanduser()
    if path.is_absolute():
        return path
    candidate = (Path.cwd() / path).resolve()
    if candidate.is_file():
        return candidate
    return (management_root() / path).resolve()


def display_path(path: Path) -> str:
    """Stable ledger label: management-relative when it lives there, else the name.

    The label must not depend on where a mutated copy is stored, so the audit of
    the same ledger bytes is identical in any directory.
    """
    try:
        return str(path.relative_to(management_root()))
    except ValueError:
        return path.name


def load_retired(path: Path) -> dict[str, dict[str, str]]:
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except OSError as exc:
        raise LedgerError(f"cannot read retired registry {path}: {exc}") from exc
    except json.JSONDecodeError as exc:
        raise LedgerError(f"retired registry {path} is not JSON: {exc}") from exc
    entries = data.get("retired") if isinstance(data, dict) else None
    if not isinstance(entries, list):
        raise LedgerError(f"retired registry {path} has no 'retired' list")
    registry: dict[str, dict[str, str]] = {}
    for entry in entries:
        if not isinstance(entry, dict):
            raise LedgerError(f"retired registry {path} has a non-object entry")
        name = entry.get("name")
        ticket = entry.get("ticket")
        reason = entry.get("reason")
        if not isinstance(name, str) or not name:
            raise LedgerError(f"retired registry {path} entry has no name")
        if not isinstance(ticket, str) or not ticket:
            raise LedgerError(f"retired registry {path} entry {name} has no ticket")
        if not isinstance(reason, str) or not reason:
            raise LedgerError(f"retired registry {path} entry {name} has no reason")
        if name in registry:
            raise LedgerError(f"retired registry {path} repeats {name}")
        registry[name] = {"ticket": ticket, "reason": reason}
    return registry


def is_built(row: dict) -> bool:
    return row["matrix"] == "built"


def guest_passed(row: dict) -> bool:
    return row["guest"] == "pass"


def is_placeholder(row: dict) -> bool:
    return row["version"] == "PLACEHOLDER" or row["first_run"] == "placeholder"


def expected_state(row: dict) -> str:
    if is_built(row):
        return "green" if guest_passed(row) else DEFERRED_GUEST
    return DEFERRED_BUILD


def classify(row: dict, retired: dict[str, dict[str, str]]) -> str:
    if row["name"] in retired:
        return RETIRED
    if is_placeholder(row):
        return PLACEHOLDER
    if is_built(row):
        if guest_passed(row):
            return REAL
        if row["guest"] == "fail":
            return DEFERRED_GUEST
        return BUILT_ONLY
    return DEFERRED_BUILD


def validate_row(row: object, index: int) -> list[str]:
    if not isinstance(row, dict):
        return [f"row {index} is not an object"]
    problems = []
    for field in REQUIRED_FIELDS:
        if field not in row:
            problems.append(f"row {index} has no '{field}'")
    if problems:
        return problems
    if not isinstance(row["n"], int) or isinstance(row["n"], bool):
        problems.append(f"row {index} 'n' is not an integer")
    for field in ("name", "build", "version", "first_run", "matrix", "guest", "state"):
        if not isinstance(row[field], str):
            problems.append(f"row {index} '{field}' is not a string")
    if not isinstance(row["ledger"], bool):
        problems.append(f"row {index} 'ledger' is not a boolean")
    for field in ("ledger_owner", "owner", "reason", "test"):
        if row[field] is not None and not isinstance(row[field], str):
            problems.append(f"row {index} '{field}' is neither string nor null")
    return problems


def collect_findings(
    rows: list[dict], retired: dict[str, dict[str, str]]
) -> tuple[list[str], list[str], list[str], dict[str, int]]:
    findings: list[str] = []
    gaps: list[str] = []
    classes: list[str] = []

    numbers: dict[int, str] = {}
    names: dict[str, int] = {}
    for row in rows:
        number = row["n"]
        name = row["name"]
        if number in numbers:
            findings.append(
                f"duplicate row number {number}: {numbers[number]} and {name}"
            )
        else:
            numbers[number] = name
        if name in names:
            findings.append(
                f"duplicate app name {name!r}: rows {names[name]} and {number}"
            )
        else:
            names[name] = number

    counts: Counter[str] = Counter()
    for row in rows:
        if row["guest"] not in GUEST_VALUES:
            findings.append(
                f"row {row['n']} ({row['name']}) has unknown guest value {row['guest']!r}"
            )
        if row["state"] not in DECLARED_STATES:
            findings.append(
                f"row {row['n']} ({row['name']}) has unknown state {row['state']!r}"
            )
        ratio = classify(row, retired)
        classes.append(ratio)
        counts[ratio] += 1

        wanted = expected_state(row)
        if row["state"] != wanted:
            findings.append(
                f"state mismatch: row {row['n']} ({row['name']}) declares "
                f"{row['state']!r}, its {row['matrix']!r}/{row['guest']!r} "
                f"evidence requires {wanted!r}"
            )
        if ratio == RETIRED and (
            is_built(row) or guest_passed(row) or row["state"] == "green"
        ):
            findings.append(
                f"retired row counted as an app: {row['name']} "
                f"({row['matrix']}/{row['guest']}/{row['state']})"
            )
        if ratio == PLACEHOLDER and (
            is_built(row) or guest_passed(row) or row["state"] == "green"
        ):
            findings.append(
                f"placeholder row counted as a real app: {row['name']} "
                f"({row['matrix']}/{row['guest']}/{row['state']})"
            )
        if ratio not in (REAL, RETIRED):
            if not row["owner"]:
                findings.append(
                    f"missing owner: row {row['n']} ({row['name']}, {ratio})"
                )
            if not row["test"]:
                findings.append(
                    f"missing next action: row {row['n']} ({row['name']}, {ratio})"
                )
            if not row["reason"]:
                gaps.append(
                    f"row {row['n']} ({row['name']}, {ratio}) has no recorded cause"
                )

    return findings, gaps, classes, dict(counts)


def validate_summary(summary: object, rows: list[dict]) -> tuple[list[str], dict, dict]:
    findings: list[str] = []
    if not isinstance(summary, dict):
        return ["ledger has no summary object"], {}, {}
    built = sum(1 for row in rows if is_built(row))
    guest_pass = sum(1 for row in rows if guest_passed(row))
    by_state = Counter(row["state"] for row in rows)
    by_state_all = {state: by_state.get(state, 0) for state in sorted(DECLARED_STATES)}
    computed = {"built": built, "guest_pass": guest_pass, "by_state": by_state_all}
    claim = {
        "rows": summary.get("rows"),
        "built": summary.get("built"),
        "guest_pass": summary.get("guest_pass"),
        "by_state": summary.get("by_state"),
    }
    if summary.get("rows") != len(rows):
        findings.append(
            f"summary claims {summary.get('rows')!r} rows, the ledger has {len(rows)}"
        )
    if summary.get("built") != built:
        findings.append(
            f"summary claims {summary.get('built')!r} built, the rows record {built}"
        )
    if summary.get("guest_pass") != guest_pass:
        findings.append(
            f"summary claims {summary.get('guest_pass')!r} guest-pass, "
            f"the rows record {guest_pass}"
        )
    if summary.get("by_state") != by_state_all:
        findings.append(
            f"summary by_state {summary.get('by_state')!r} does not match the rows "
            f"{by_state_all!r}"
        )
    return findings, computed, claim


def build_audit(
    data: object, matrix_path: Path, matrix_sha: str, retired: dict[str, dict[str, str]]
) -> tuple[dict, list[dict], list[str]]:
    if not isinstance(data, dict):
        raise LedgerError(f"{matrix_path} is not a JSON object")
    raw_rows = data.get("rows")
    if not isinstance(raw_rows, list):
        raise LedgerError(f"{matrix_path} has no 'rows' list")

    findings: list[str] = []
    rows: list[dict] = []
    for index, row in enumerate(raw_rows):
        problems = validate_row(row, index)
        if problems:
            findings.extend(problems)
            continue
        rows.append(row)

    if not findings:
        row_findings, gaps, classes, class_counts = collect_findings(rows, retired)
        findings.extend(row_findings)
    else:
        # Field validation failed: classify what parsed so the report is complete.
        gaps = []
        classes = [classify(row, retired) for row in rows]
        class_counts = dict(Counter(classes))

    summary_findings, computed, claim = validate_summary(data.get("summary"), rows)
    findings.extend(summary_findings)

    real_rows = [row for row, ratio in zip(rows, classes) if ratio == REAL]
    real = len(real_rows)
    shortfall = max(0, TARGET - real)
    verdict = "GO" if shortfall == 0 else "NO-GO"

    missing = [
        {
            "n": row["n"],
            "name": row["name"],
            "class": ratio,
            "owner": row["owner"],
            "reason": row["reason"],
            "next_action": row["test"],
        }
        for row, ratio in zip(rows, classes)
        if ratio not in (REAL, RETIRED)
    ]
    missing.sort(key=lambda item: item["n"])

    excluded_retired = [
        {
            "n": row["n"],
            "name": row["name"],
            "ticket": retired[row["name"]]["ticket"],
            "reason": retired[row["name"]]["reason"],
        }
        for row, ratio in zip(rows, classes)
        if ratio == RETIRED
    ]
    excluded_placeholder = [
        {"n": row["n"], "name": row["name"], "version": row["version"]}
        for row, ratio in zip(rows, classes)
        if ratio == PLACEHOLDER
    ]

    audit = {
        "version": 1,
        "ticket": TICKET,
        "source": {
            "matrix": display_path(matrix_path),
            "sha256": matrix_sha,
            "ledger_ticket": data.get("ticket"),
            "candidate": data.get("candidate"),
        },
        "target": TARGET,
        "rows": len(rows),
        "computed": computed,
        "claim": claim,
        "claim_consistent": not summary_findings,
        "classes": {name: class_counts.get(name, 0) for name in CLASSES},
        "real": real,
        "shortfall": shortfall,
        "verdict": verdict,
        "real_apps": [
            {"n": row["n"], "name": row["name"], "version": row["version"]}
            for row in sorted(real_rows, key=lambda item: item["n"])
        ],
        "missing_apps": missing,
        "excluded": {
            "retired": sorted(excluded_retired, key=lambda item: item["n"]),
            "placeholder": sorted(excluded_placeholder, key=lambda item: item["n"]),
        },
        "evidence_gaps": sorted(gaps),
        "findings": sorted(findings),
    }
    return audit, rows, classes


def cell(value: object) -> str:
    text = "" if value is None else str(value)
    return text.replace("\\", "\\\\").replace("|", "\\|").replace("\n", " ")


def render_tsv(rows: list[dict], classes: list[str]) -> str:
    lines = ["n\tname\tclass\tmatrix\tguest\tstate\towner\treason"]
    for row, ratio in zip(rows, classes):
        fields = [
            str(row["n"]),
            row["name"],
            ratio,
            row["matrix"],
            row["guest"],
            row["state"],
            row["owner"] or "",
            (row["reason"] or "").replace("\t", " ").replace("\n", " "),
        ]
        lines.append("\t".join(fields))
    return "\n".join(lines) + "\n"


def render_markdown(audit: dict) -> str:
    out = ["# K600 app-target audit", ""]
    source = audit["source"]
    out.append(f"Ledger: `{source['matrix']}` (sha256 `{source['sha256']}`).")
    out.append(f"Ledger ticket: {source['ledger_ticket']}; candidate: `{source['candidate']}`.")
    out.append("")
    out.append(f"Target: {audit['target']} real built-and-guest-qualified apps.")
    out.append(
        f"Real: {audit['real']}; shortfall: {audit['shortfall']}; "
        f"verdict: **{audit['verdict']}**."
    )
    out.append("")
    out.append("## Class counts")
    out.append("")
    out.append("| class | rows |")
    out.append("|---|---|")
    for name in CLASSES:
        out.append(f"| {name} | {audit['classes'][name]} |")
    out.append(f"| total | {audit['rows']} |")
    out.append("")
    out.append(f"## Real apps ({len(audit['real_apps'])})")
    out.append("")
    out.append("| n | app | version |")
    out.append("|---|---|---|")
    for row in audit["real_apps"]:
        out.append(f"| {row['n']} | {cell(row['name'])} | {cell(row['version'])} |")
    out.append("")
    out.append(f"## Missing apps ({len(audit['missing_apps'])})")
    out.append("")
    out.append("| n | app | class | owner | cause | next action |")
    out.append("|---|---|---|---|---|---|")
    for row in audit["missing_apps"]:
        out.append(
            f"| {row['n']} | {cell(row['name'])} | {row['class']} | "
            f"{cell(row['owner'])} | {cell(row['reason'])} | "
            f"{cell(row['next_action'])} |"
        )
    out.append("")
    out.append("## Excluded from the count")
    out.append("")
    out.append("| n | app | exclusion | detail |")
    out.append("|---|---|---|---|")
    for row in audit["excluded"]["retired"]:
        out.append(
            f"| {row['n']} | {cell(row['name'])} | retired {cell(row['ticket'])} | "
            f"{cell(row['reason'])} |"
        )
    for row in audit["excluded"]["placeholder"]:
        out.append(
            f"| {row['n']} | {cell(row['name'])} | placeholder | "
            f"version {cell(row['version'])} |"
        )
    out.append("")
    if audit["evidence_gaps"]:
        out.append("## Evidence gaps")
        out.append("")
        for gap in audit["evidence_gaps"]:
            out.append(f"- {gap}")
        out.append("")
    if audit["findings"]:
        out.append("## Findings")
        out.append("")
        for finding in audit["findings"]:
            out.append(f"- {finding}")
        out.append("")
    return "\n".join(out)


def write_outputs(
    out_dir: Path, audit: dict, rows: list[dict], classes: list[str]
) -> None:
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "audit.json").write_text(
        json.dumps(audit, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    (out_dir / "audit.tsv").write_text(
        render_tsv(rows, classes), encoding="utf-8"
    )
    (out_dir / "audit.md").write_text(render_markdown(audit), encoding="utf-8")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Audit the K600 package ledger against the 100-app target."
    )
    parser.add_argument("--matrix", required=True, help="K600 matrix JSON")
    parser.add_argument(
        "--out",
        default=None,
        help=f"output directory (default: management root {DEFAULT_OUT})",
    )
    parser.add_argument(
        "--retired",
        default=str(DEFAULT_RETIRED),
        help="retired/out-of-target registry JSON",
    )
    args = parser.parse_args(argv)

    try:
        matrix_path = resolve_matrix(args.matrix)
        if not matrix_path.is_file():
            raise LedgerError(f"matrix not found: {args.matrix}")
        matrix_sha = hashlib.sha256(matrix_path.read_bytes()).hexdigest()
        data = json.loads(matrix_path.read_text(encoding="utf-8"))
        retired = load_retired(Path(args.retired))
        audit, rows, classes = build_audit(data, matrix_path, matrix_sha, retired)
    except (LedgerError, json.JSONDecodeError) as exc:
        print(f"k600-audit: error: {exc}", file=sys.stderr)
        return 2

    out_dir = Path(args.out).expanduser() if args.out else management_root() / DEFAULT_OUT
    write_outputs(out_dir.resolve(), audit, rows, classes)

    classes_text = " ".join(
        f"{name}={audit['classes'][name]}" for name in CLASSES
    )
    print(
        f"k600-audit: rows={audit['rows']} {classes_text} target={audit['target']} "
        f"real={audit['real']} shortfall={audit['shortfall']} "
        f"verdict={audit['verdict']}"
    )
    if audit["findings"]:
        for finding in audit["findings"]:
            print(f"k600-audit: {finding}", file=sys.stderr)
        return 1
    print("k600-audit: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
