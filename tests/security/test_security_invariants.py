# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

"""S866 contract tests for the security-invariant matrix runner.

The runner is the audit's measurement tool, so these tests bind the matrix to the ticket's
requirements: every F requirement and the two R02 checks must have one row with a runnable
command, the host matrix must produce a hashed artifact per row, and an unknown flag must be
rejected. The kernel QEMU rows are not run here; the report records their measured command,
exit code and artifact.
"""

from __future__ import annotations

import hashlib
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts" / "security-invariants.sh"
REQUIRED = {
    "F01": "S866-R01",
    "F02": "S866-R01",
    "F03": "S866-R01",
    "F04": "S866-R01",
    "F05": "S866-R01",
    "F07": "S866-R01",
    "F10": "S866-R01",
    "ENTROPY": "S866-R02",
    "CAPTURE": "S866-R02",
}


def run(*args: str, timeout: int = 30) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["sh", str(SCRIPT), *args],
        cwd=ROOT,
        text=True,
        capture_output=True,
        timeout=timeout,
    )


def parse_rows(text: str) -> list[dict[str, str]]:
    rows = []
    for line in text.splitlines():
        if not line or line.startswith("security-invariants:"):
            continue
        fields = line.split("\t")
        if len(fields) == 4:
            keys = ("id", "requirement", "kind", "command")
        elif len(fields) == 8:
            keys = (
                "id",
                "requirement",
                "kind",
                "state",
                "exit",
                "command",
                "artifact",
                "sha256",
            )
        else:
            raise AssertionError(f"malformed row: {line!r}")
        rows.append(dict(zip(keys, fields, strict=True)))
    return rows


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    digest.update(path.read_bytes())
    return digest.hexdigest()


def test_list_covers_every_requirement_once() -> None:
    done = run("--list")
    assert done.returncode == 0, done.stderr
    rows = parse_rows(done.stdout)
    ids = [row["id"] for row in rows]
    assert len(ids) == len(set(ids)), f"duplicate row id: {ids}"
    for row_id, requirement in REQUIRED.items():
        row = next((row for row in rows if row["id"] == row_id), None)
        assert row is not None, f"missing row {row_id}"
        assert row["requirement"] == requirement, row
        assert row["command"].strip(), row
        assert row["kind"] in {"host", "qemu"}, row


def test_negative_rows_select_the_fail_closed_and_isolation_cases() -> None:
    done = run("--list")
    assert done.returncode == 0, done.stderr
    rows = {row["id"]: row for row in parse_rows(done.stdout)}
    assert "entropy-getrandom-none" in rows["ENTROPYQ"]["command"]
    assert "capture-integrity-x86_64-smp4" in rows["CAPTURE"]["command"]
    assert "tests/security/entropy/Cargo.toml" in rows["CONTRACT"]["command"]


def test_host_matrix_is_green_and_hash_bound(tmp_path: Path) -> None:
    done = run("--host", "--artifacts", str(tmp_path), timeout=300)
    assert done.returncode == 0, done.stdout + done.stderr
    rows = parse_rows((tmp_path / "rows.tsv").read_text())
    host = [row for row in rows if row["kind"] == "host"]
    assert {row["id"] for row in host} == {
        "F01",
        "F02",
        "F03",
        "F05",
        "F10",
        "ENTROPY",
        "CONTRACT",
    }
    for row in host:
        assert row["state"] == "MET", row
        assert row["exit"] == "0", row
        artifact = Path(row["artifact"])
        assert artifact.is_absolute() or (ROOT / artifact).is_file()
        assert artifact.is_file(), row
        assert sha256(artifact) == row["sha256"], row
    deferred = [row for row in rows if row["kind"] == "qemu"]
    assert deferred and all(row["state"] == "DEFERRED" for row in deferred), deferred


def test_unknown_flag_is_rejected() -> None:
    done = run("--not-a-mode")
    assert done.returncode == 2, done.stdout + done.stderr


if __name__ == "__main__":
    sys.exit("run through pytest")
