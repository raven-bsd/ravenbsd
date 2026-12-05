#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Tests for the K600 app-target audit checker.

Each test drives the real command line on a synthetic ledger, so the exit
status, the findings and the three output artifacts are the behaviour under
test. The four red conditions from S867-R03 are covered explicitly: a duplicate
row, a deferred row admitted as built, a retired row counted as an app and a
missing owner.
"""

from __future__ import annotations

import json
import subprocess
import sys
from collections import Counter
from pathlib import Path

CHECK = Path(__file__).with_name("check.py")


def make_row(
    n: int,
    name: str,
    *,
    matrix: str = "built",
    guest: str = "pass",
    state: str = "green",
    version: str = "1.0",
    first_run: str = "built",
    ledger: bool = False,
    ledger_owner: str | None = None,
    owner: str | None = None,
    reason: str | None = None,
    test: str | None = None,
) -> dict:
    return {
        "n": n,
        "name": name,
        "build": "ac",
        "version": version,
        "first_run": first_run,
        "ledger": ledger,
        "ledger_owner": ledger_owner,
        "matrix": matrix,
        "matrix_detail": "",
        "guest": guest,
        "guest_exit": None,
        "guest_missing_libs": [],
        "state": state,
        "owner": owner,
        "reason": reason,
        "test": test,
    }


def base_rows() -> list[dict]:
    return [
        make_row(1, "coreutils"),
        make_row(2, "bash"),
        make_row(
            3,
            "zlib",
            guest="deferred-artifact",
            state="deferred-guest",
            owner="K600-MATRIX",
            reason="no executable in the install tree",
            test="guest zlib",
        ),
        make_row(
            4,
            "openssl",
            guest="fail",
            state="deferred-guest",
            owner="K600-HARNESS",
            reason="guest probe could not start",
            test="guest openssl",
        ),
        make_row(
            5,
            "toybox",
            matrix="failed",
            guest="not-selected",
            state="deferred-build",
            owner="K600-LIBC",
            reason="compile error",
            test="build toybox",
        ),
        make_row(
            6,
            "fmt",
            matrix="placeholder",
            guest="not-selected",
            state="deferred-build",
            version="PLACEHOLDER",
            owner="K600-HARNESS",
            reason="version not frozen",
            test="build fmt",
        ),
        make_row(
            7,
            "meson",
            matrix="blocked-by:python3",
            guest="not-selected",
            state="deferred-build",
            version="PLACEHOLDER",
            first_run="placeholder",
            ledger=True,
            ledger_owner="K600-194",
            owner="K600-HARNESS",
            reason="blocked by python3",
            test="build meson",
        ),
        make_row(
            8,
            "mercurial",
            matrix="blocked-by:python3",
            guest="not-selected",
            state="deferred-build",
            version="PLACEHOLDER",
            first_run="placeholder",
            ledger=True,
            ledger_owner="K600-193",
            owner="K600-HARNESS",
            reason="blocked by python3",
            test="build mercurial",
        ),
    ]


def ledger(rows: list[dict]) -> dict:
    by_state = Counter(row["state"] for row in rows)
    summary = {
        "rows": len(rows),
        "built": sum(1 for row in rows if row["matrix"] == "built"),
        "guest_pass": sum(1 for row in rows if row["guest"] == "pass"),
        "by_state": {
            state: by_state.get(state, 0)
            for state in ("deferred-build", "deferred-guest", "green")
        },
    }
    return {
        "version": 1,
        "ticket": "K600-FINAL",
        "candidate": "0" * 40,
        "inputs": {},
        "summary": summary,
        "rows": rows,
    }


def run(tmp_path: Path, data: dict, name: str = "matrix.json"):
    tmp_path.mkdir(parents=True, exist_ok=True)
    matrix = tmp_path / name
    matrix.write_text(json.dumps(data), encoding="utf-8")
    out = tmp_path / "out"
    proc = subprocess.run(
        [
            sys.executable,
            str(CHECK),
            "--matrix",
            str(matrix),
            "--out",
            str(out),
        ],
        capture_output=True,
        text=True,
        timeout=60,
    )
    audit_path = out / "audit.json"
    audit = json.loads(audit_path.read_text(encoding="utf-8")) if audit_path.is_file() else None
    return proc, audit, out


def test_valid_ledger_counts_and_verdict(tmp_path: Path) -> None:
    proc, audit, out = run(tmp_path, ledger(base_rows()))

    assert proc.returncode == 0, proc.stderr
    assert audit is not None
    assert audit["rows"] == 8
    assert audit["real"] == 2
    assert audit["shortfall"] == 98
    assert audit["verdict"] == "NO-GO"
    assert audit["claim_consistent"] is True
    assert audit["classes"] == {
        "real": 2,
        "built-only": 1,
        "deferred-guest": 1,
        "deferred-build": 1,
        "placeholder": 1,
        "retired": 2,
    }
    assert [row["name"] for row in audit["real_apps"]] == ["coreutils", "bash"]
    assert [row["name"] for row in audit["missing_apps"]] == [
        "zlib",
        "openssl",
        "toybox",
        "fmt",
    ]
    assert [row["name"] for row in audit["excluded"]["retired"]] == ["meson", "mercurial"]
    assert [row["name"] for row in audit["excluded"]["placeholder"]] == ["fmt"]
    assert audit["evidence_gaps"] == []
    assert audit["findings"] == []
    for name in ("audit.json", "audit.tsv", "audit.md"):
        assert (out / name).is_file()
    tsv = (out / "audit.tsv").read_text(encoding="utf-8").splitlines()
    assert len(tsv) == 9


def test_duplicate_row_number_fails(tmp_path: Path) -> None:
    rows = base_rows()
    rows.append(
        make_row(
            5,
            "duplicate-number",
            matrix="failed",
            guest="not-selected",
            state="deferred-build",
            owner="K600-LIBC",
            reason="compile error",
            test="build duplicate-number",
        )
    )
    proc, audit, _ = run(tmp_path, ledger(rows))

    assert proc.returncode == 1
    assert audit is not None
    assert any("duplicate row number 5" in finding for finding in audit["findings"])


def test_duplicate_app_name_fails(tmp_path: Path) -> None:
    rows = base_rows()
    rows.append(
        make_row(
            9,
            "zlib",
            matrix="failed",
            guest="not-selected",
            state="deferred-build",
            owner="K600-LIBC",
            reason="compile error",
            test="build zlib",
        )
    )
    proc, audit, _ = run(tmp_path, ledger(rows))

    assert proc.returncode == 1
    assert audit is not None
    assert any("duplicate app name 'zlib'" in finding for finding in audit["findings"])


def test_deferred_row_counted_as_built_fails(tmp_path: Path) -> None:
    rows = base_rows()
    rows[4]["state"] = "green"  # toybox: matrix still failed, guest not selected
    proc, audit, _ = run(tmp_path, ledger(rows))

    assert proc.returncode == 1
    assert audit is not None
    assert any(
        "state mismatch: row 5 (toybox)" in finding for finding in audit["findings"]
    )


def test_retired_row_counted_as_app_fails(tmp_path: Path) -> None:
    rows = base_rows()
    rows[7]["matrix"] = "built"
    rows[7]["guest"] = "pass"
    rows[7]["state"] = "green"
    rows[7]["owner"] = None
    rows[7]["reason"] = None
    rows[7]["test"] = None
    proc, audit, _ = run(tmp_path, ledger(rows))

    assert proc.returncode == 1
    assert audit is not None
    assert any(
        "retired row counted as an app: mercurial" in finding
        for finding in audit["findings"]
    )
    assert audit["real"] == 2


def test_placeholder_row_counted_as_real_fails(tmp_path: Path) -> None:
    rows = base_rows()
    rows[5]["matrix"] = "built"
    rows[5]["guest"] = "pass"
    rows[5]["state"] = "green"
    proc, audit, _ = run(tmp_path, ledger(rows))

    assert proc.returncode == 1
    assert audit is not None
    assert any(
        "placeholder row counted as a real app: fmt" in finding
        for finding in audit["findings"]
    )
    assert audit["real"] == 2


def test_missing_owner_fails(tmp_path: Path) -> None:
    rows = base_rows()
    rows[4]["owner"] = None
    proc, audit, _ = run(tmp_path, ledger(rows))

    assert proc.returncode == 1
    assert audit is not None
    assert any(
        "missing owner: row 5 (toybox, deferred-build)" in finding
        for finding in audit["findings"]
    )


def test_missing_next_action_fails(tmp_path: Path) -> None:
    rows = base_rows()
    rows[4]["test"] = None
    proc, audit, _ = run(tmp_path, ledger(rows))

    assert proc.returncode == 1
    assert audit is not None
    assert any(
        "missing next action: row 5 (toybox, deferred-build)" in finding
        for finding in audit["findings"]
    )


def test_summary_claim_mismatch_fails(tmp_path: Path) -> None:
    data = ledger(base_rows())
    data["summary"]["built"] += 1
    proc, audit, _ = run(tmp_path, data)

    assert proc.returncode == 1
    assert audit is not None
    assert audit["claim_consistent"] is False
    assert any("summary claims 5 built" in finding for finding in audit["findings"])


def test_audit_is_deterministic(tmp_path: Path) -> None:
    data = ledger(base_rows())
    first, _, first_out = run(tmp_path / "one", data)
    second, _, second_out = run(tmp_path / "two", data)

    assert first.returncode == 0
    assert second.returncode == 0
    for name in ("audit.json", "audit.tsv", "audit.md"):
        assert (first_out / name).read_bytes() == (second_out / name).read_bytes()
