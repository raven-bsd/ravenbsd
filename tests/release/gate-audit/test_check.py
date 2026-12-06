# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Negative and positive tests for the independent 0.1.0 gate-board audit."""

from __future__ import annotations

import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

CHECK = Path(os.environ.get("GATE_AUDIT_CHECK", Path(__file__).with_name("check.py")))
COMMAND = "timeout 60 sh tests/boot/gate.sh --runs 1"
GIT_ID = (
    "-c",
    "user.name=Gate Audit Test",
    "-c",
    "user.email=gate-audit@example.invalid",
)


def git(repo: Path, *args: str) -> None:
    subprocess.run(["git", "-C", str(repo), *GIT_ID, *args], check=True)


def rev(repo: Path, name: str = "HEAD") -> str:
    result = subprocess.run(
        ["git", "-C", str(repo), "rev-parse", name],
        text=True,
        stdout=subprocess.PIPE,
        check=True,
    )
    return result.stdout.strip()


@pytest.fixture
def world(tmp_path: Path) -> SimpleNamespace:
    repo = tmp_path / "product"
    repo.mkdir()
    git(repo, "init", "-q", "-b", "master")
    (repo / "file.txt").write_text("base\n", encoding="utf-8")
    git(repo, "add", "file.txt")
    git(repo, "commit", "-qm", "base")
    base = rev(repo)

    (repo / "file.txt").write_text("current\n", encoding="utf-8")
    git(repo, "commit", "-qam", "current")
    current = rev(repo)

    git(repo, "checkout", "-qb", "feature", base)
    (repo / "file.txt").write_text("feature\n", encoding="utf-8")
    git(repo, "commit", "-qam", "feature")
    feature = rev(repo)
    git(repo, "checkout", "-q", "master")

    mgmt = tmp_path / "mgmt"
    (mgmt / "tickets/evidence/artifacts/test").mkdir(parents=True)
    return SimpleNamespace(repo=repo, mgmt=mgmt, base=base, current=current, feature=feature)


def artifact_path(world: SimpleNamespace, name: str) -> str:
    return f"tickets/evidence/artifacts/test/{name}"


def write_artifact(
    world: SimpleNamespace,
    name: str,
    *,
    gate: str,
    commit: str,
    state: str = "PASS",
    exit_code: int = 0,
    command: str = COMMAND,
    listed: list[str] | None = None,
) -> str:
    rel = artifact_path(world, name)
    payload = {
        "gate": gate,
        "state": state,
        "commit": commit,
        "command": command,
        "exit": exit_code,
        "artifacts": listed or [],
    }
    (world.mgmt / rel).write_text(json.dumps(payload, indent=2), encoding="utf-8")
    return rel


def digest(world: SimpleNamespace, rel: str) -> str:
    return hashlib.sha256((world.mgmt / rel).read_bytes()).hexdigest()


def write_board(
    world: SimpleNamespace,
    rows: list[dict[str, str]],
    *,
    current: str | None = None,
    sha_column: bool = True,
) -> str:
    columns = ["Gate", "State", "Commit", "Command", "Artifact"]
    if sha_column:
        columns.append("Artifact SHA-256")
    columns.append("Owner")
    lines = [
        "# Test release gate board",
        "",
        f"Board commit for this revision: `{current or world.current}` (test);",
        "the audit branch adds only the checker and its tests.",
        "",
        "| " + " | ".join(columns) + " |",
        "|" + "|".join("---" for _ in columns) + "|",
    ]
    for row in rows:
        cells = [
            row["gate"],
            row["state"],
            row.get("commit", world.current),
            row.get("command", COMMAND),
            row.get("artifact", ""),
        ]
        if sha_column:
            sha = row.get("sha256") or ""
            if not sha and row.get("artifact"):
                path = world.mgmt / row["artifact"]
                sha = digest(world, row["artifact"]) if path.is_file() else ""
            cells.append(sha)
        cells.append(row.get("owner", "tester"))
        lines.append("| " + " | ".join(cells) + " |")
    rel = "tickets/RELEASE-GATE-BOARD.md"
    (world.mgmt / rel).write_text("\n".join(lines) + "\n", encoding="utf-8")
    return rel


def run_check(world: SimpleNamespace, board: str, *extra: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [
            sys.executable,
            str(CHECK),
            "--board",
            board,
            "--evidence",
            "tickets/evidence",
            "--repo",
            str(world.repo),
            "--mgmt-root",
            str(world.mgmt),
            *extra,
        ],
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        check=False,
    )


def test_current_artifact_passes(world: SimpleNamespace) -> None:
    artifact = write_artifact(world, "kvm1.json", gate="KVM 1", commit=world.current)
    board = write_board(
        world, [{"gate": "KVM 1", "state": "PASS", "artifact": artifact}]
    )
    result = run_check(world, board)
    assert result.returncode == 0, result.stderr
    assert "gate-audit: PASS" in result.stdout


def test_branch_only_artifact_is_rejected(world: SimpleNamespace) -> None:
    artifact = write_artifact(world, "kvm1.json", gate="KVM 1", commit=world.feature)
    board = write_board(
        world,
        [
            {
                "gate": "KVM 1",
                "state": "PASS",
                "commit": world.feature,
                "artifact": artifact,
            }
        ],
    )
    result = run_check(world, board)
    assert result.returncode == 1
    assert "branch-only artifact" in result.stderr


def test_wrong_commit_artifact_is_rejected(world: SimpleNamespace) -> None:
    artifact = write_artifact(world, "kvm1.json", gate="KVM 1", commit=world.base)
    board = write_board(
        world, [{"gate": "KVM 1", "state": "PASS", "artifact": artifact}]
    )
    result = run_check(world, board)
    assert result.returncode == 1
    assert "wrong-commit artifact" in result.stderr


def test_missing_artifact_is_rejected(world: SimpleNamespace) -> None:
    board = write_board(
        world,
        [
            {
                "gate": "KVM 1",
                "state": "PASS",
                "artifact": "tickets/evidence/artifacts/test/absent.json",
            }
        ],
    )
    result = run_check(world, board)
    assert result.returncode == 1
    assert "missing artifact" in result.stderr


def test_stale_row_marked_met_is_rejected(world: SimpleNamespace) -> None:
    artifact = write_artifact(world, "kvm1.json", gate="KVM 1", commit=world.base)
    board = write_board(
        world,
        [
            {
                "gate": "KVM 1",
                "state": "MET",
                "commit": world.base,
                "artifact": artifact,
            }
        ],
    )
    result = run_check(world, board)
    assert result.returncode == 1
    assert "stale row marked MET" in result.stderr


def test_hardware_row_marked_met_is_rejected(world: SimpleNamespace) -> None:
    artifact = write_artifact(
        world, "pi4.json", gate="Pi 4 HDMI/E-Ink", commit=world.current
    )
    board = write_board(
        world,
        [
            {
                "gate": "Pi 4 HDMI/E-Ink",
                "state": "PASS",
                "artifact": artifact,
            }
        ],
    )
    result = run_check(world, board)
    assert result.returncode == 1
    assert "hardware row marked" in result.stderr


def test_hardware_row_with_hardware_state_is_accepted(world: SimpleNamespace) -> None:
    board = write_board(
        world,
        [
            {
                "gate": "Pi 4 HDMI/E-Ink",
                "state": "HARDWARE",
                "artifact": "-",
            }
        ],
    )
    result = run_check(world, board)
    assert result.returncode == 0, result.stderr
    assert "gate-audit: PASS" in result.stdout


def test_unknown_state_is_rejected(world: SimpleNamespace) -> None:
    board = write_board(
        world,
        [{"gate": "KVM 1", "state": "GREEN", "artifact": "-"}],
    )
    result = run_check(world, board)
    assert result.returncode == 1
    assert "unknown state" in result.stderr
