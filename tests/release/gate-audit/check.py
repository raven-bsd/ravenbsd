#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Independent audit of the 0.1.0 release gate board.

The board is the single truthful view of every 0.1.0 gate.  This checker is
deliberately separate from the board's own generator: it reads the board, the
artifact each row names and the product repository, and rejects any MET/PASS
row that is not backed by an artifact measured at the current product commit.

Rejections are fail-closed and named:

- a branch-only artifact (its commit is not reachable from the audited commit);
- a wrong-commit artifact (the manifest commit differs from the row commit);
- a missing artifact;
- a stale row marked MET/PASS (the row commit is not the audited commit);
- a hardware row marked MET/PASS (Pi 4 / HDMI / E-Ink evidence is not a host run).

Non-MET states (FAIL, STALE, BLOCKED, PENDING, HARDWARE) are accepted as
explicit states; the audit never deletes a stale row, it only refuses to call it
current.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve()
PRODUCT_ROOT = HERE.parents[3]
sys.path.insert(0, str(HERE.parents[1] / "evidence"))

import mgmt  # noqa: E402

MET_STATES = {"MET", "PASS"}
NON_MET_STATES = {"FAIL", "STALE", "BLOCKED", "PENDING", "HARDWARE"}
KNOWN_STATES = MET_STATES | NON_MET_STATES
HARDWARE_RE = re.compile(r"\bpi\s*4\b|hdmi|e-?ink", re.IGNORECASE)
COMMIT_RE = re.compile(r"^[0-9a-f]{7,64}$")
HEADER_COMMIT_RE = re.compile(
    r"Board commit for this revision:\s*`?([0-9a-f]{7,64})`?", re.IGNORECASE
)

COLUMN_NAMES = {
    "gate": "gate",
    "state": "state",
    "commit": "commit",
    "command": "command",
    "artifact": "artifact",
    "owner": "owner",
    "artifactsha256": "sha256",
    "sha256": "sha256",
}


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def normalize_commit(value: str) -> str:
    return value.strip().strip("`").lower()


def same_commit(left: str, right: str) -> bool:
    """A full SHA equals its recorded abbreviation."""
    left = normalize_commit(left)
    right = normalize_commit(right)
    if not left or not right or not COMMIT_RE.match(left) or not COMMIT_RE.match(right):
        return False
    shorter, longer = sorted((left, right), key=len)
    return longer.startswith(shorter)


def git_commit_exists(repo: Path, commit: str) -> bool:
    result = subprocess.run(
        ["git", "-C", str(repo), "cat-file", "-e", f"{commit}^{{commit}}"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    return result.returncode == 0


def reachable_from(repo: Path, commit: str, current: str) -> bool:
    if same_commit(commit, current):
        return True
    if not git_commit_exists(repo, commit) or not git_commit_exists(repo, current):
        return False
    result = subprocess.run(
        ["git", "-C", str(repo), "merge-base", "--is-ancestor", commit, current],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    return result.returncode == 0


def is_current(commit: str, current: str) -> bool:
    """True when the recorded commit is the audited product commit."""
    return same_commit(commit, current)


def cell_key(name: str) -> str:
    return re.sub(r"[^a-z0-9]+", "", name.lower())


def split_row(line: str) -> list[str]:
    return [cell.strip() for cell in line.strip().strip("|").split("|")]


def parse_board(path: Path) -> tuple[str, dict[str, int], list[dict[str, str]]]:
    text = path.read_text(encoding="utf-8", errors="replace")
    header_commit = ""
    match = HEADER_COMMIT_RE.search(text)
    if match:
        header_commit = match.group(1).lower()

    columns: dict[str, int] = {}
    rows: list[dict[str, str]] = []
    for line in text.splitlines():
        if not line.startswith("|"):
            continue
        cells = split_row(line)
        if not columns:
            candidate = {}
            for index, name in enumerate(cells):
                key = COLUMN_NAMES.get(cell_key(name))
                if key:
                    candidate[key] = index
            if "gate" in candidate and "state" in candidate:
                columns = candidate
            continue
        if all(set(cell) <= {"-", ":", " "} for cell in cells):
            continue
        if len(cells) <= max(columns.values()):
            continue
        row = {}
        for key, index in columns.items():
            row[key] = cells[index] if index < len(cells) else ""
        rows.append(row)
    return header_commit, columns, rows


def resolve_under(root: Path, value: str) -> Path:
    path = Path(value)
    if not path.is_absolute():
        path = root / path
    return path.resolve()


def resolve_artifact(
    evidence_root: Path, mgmt_root: Path, value: str
) -> tuple[Path | None, str | None]:
    value = value.strip()
    if not value or value in {"-", "unknown"}:
        return None, "no artifact is named"
    path = Path(value)
    if not path.is_absolute():
        path = mgmt_root / path
    path = path.resolve()
    try:
        path.relative_to(evidence_root)
    except ValueError:
        return None, f"artifact {value} is outside the evidence root {evidence_root}"
    return path, None


def load_manifest(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8", errors="replace"))


def audit_row(
    row: dict[str, str],
    *,
    evidence_root: Path,
    mgmt_root: Path,
    repo: Path,
    current: str,
    has_sha_column: bool,
) -> list[str]:
    gate = row.get("gate", "")
    state = row.get("state", "").strip().upper()
    commit = normalize_commit(row.get("commit", ""))
    command = row.get("command", "").strip()
    artifact_value = row.get("artifact", "").strip()

    problems: list[str] = []
    if state not in KNOWN_STATES:
        return [f"unknown state {state!r}; expected one of {sorted(KNOWN_STATES)}"]

    if HARDWARE_RE.search(gate) and state in MET_STATES:
        return [
            f"hardware row marked {state}: {gate!r} needs the owner's Pi 4 / panel run, "
            "not a QEMU or host check"
        ]

    if state == "HARDWARE":
        path, _ = resolve_artifact(evidence_root, mgmt_root, artifact_value)
        if path is not None and path.is_file() and path.suffix == ".json":
            try:
                manifest = load_manifest(path)
            except (OSError, ValueError):
                manifest = {}
            if str(manifest.get("state", "")).upper() in MET_STATES and same_commit(
                str(manifest.get("commit", "")), current
            ):
                problems.append(
                    f"hardware row carries a current-commit PASS manifest {path}"
                )
        return problems

    if state not in MET_STATES:
        return problems

    path, problem = resolve_artifact(evidence_root, mgmt_root, artifact_value)
    if problem:
        return [f"missing artifact: {problem}"]
    if path is None or not path.is_file():
        return [f"missing artifact: {artifact_value or '(none)'} does not exist"]

    if not commit:
        problems.append("row has no measured commit")

    if not reachable_from(repo, commit, current):
        problems.append(
            f"branch-only artifact: commit {commit or '(none)'} is not reachable "
            f"from the audited commit {current}"
        )

    if not is_current(commit, current):
        problems.append(
            f"stale row marked {state}: commit {commit or '(none)'} is not the "
            f"audited commit {current}"
        )

    if path.suffix != ".json":
        problems.append(
            f"artifact {artifact_value} is not a JSON manifest; command, exit and "
            "commit cannot be verified"
        )
        return problems

    try:
        manifest = load_manifest(path)
    except (OSError, ValueError) as error:
        return problems + [f"artifact {artifact_value} is not valid JSON: {error}"]

    manifest_state = str(manifest.get("state", "")).upper()
    manifest_commit = str(manifest.get("commit", ""))
    manifest_gate = str(manifest.get("gate", ""))
    manifest_command = str(manifest.get("command", ""))
    manifest_exit = manifest.get("exit")

    if manifest_state not in MET_STATES:
        problems.append(
            f"artifact manifest state {manifest_state or '(missing)'} is not MET/PASS"
        )
    if manifest_gate and manifest_gate != gate:
        problems.append(
            f"artifact manifest gate {manifest_gate!r} does not match row gate {gate!r}"
        )
    if not isinstance(manifest_exit, int) or manifest_exit != 0:
        problems.append(f"artifact manifest exit {manifest_exit!r} is not 0")
    if manifest_command != command:
        problems.append("artifact manifest command does not match the row command")
    if not same_commit(manifest_commit, commit):
        problems.append(
            f"wrong-commit artifact: manifest commit {manifest_commit or '(none)'} "
            f"does not match row commit {commit or '(none)'}"
        )

    for listed in manifest.get("artifacts", []):
        listed_path = Path(str(listed))
        if not listed_path.is_absolute():
            listed_path = mgmt_root / listed_path
        if not listed_path.resolve().is_file():
            problems.append(f"listed artifact {listed} does not exist")

    if has_sha_column:
        recorded = row.get("sha256", "").strip().lower()
        actual = sha256(path)
        if not recorded:
            problems.append("row does not name the artifact SHA-256")
        elif recorded != actual:
            problems.append(
                f"artifact SHA-256 mismatch: row {recorded} != file {actual}"
            )
    else:
        problems.append(
            "board has no Artifact SHA-256 column; a MET row must name its hash"
        )

    return problems


def audit(
    board_path: Path,
    evidence_root: Path,
    mgmt_root: Path,
    repo: Path,
    current_commit: str | None,
) -> tuple[str, int, int, list[tuple[str, list[str]]]]:
    header_commit, columns, rows = parse_board(board_path)
    if not rows:
        raise SystemExit(f"gate-audit: no gate rows found in {board_path}")
    missing = [name for name in ("gate", "state", "commit", "command", "artifact", "owner")
               if name not in columns]
    if missing:
        raise SystemExit(
            f"gate-audit: board {board_path} is missing column(s): {', '.join(missing)}"
        )

    current = (current_commit or header_commit).lower()
    if not current:
        result = subprocess.run(
            ["git", "-C", str(repo), "rev-parse", "HEAD"],
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            check=False,
        )
        current = result.stdout.strip().lower()
    if not current:
        raise SystemExit("gate-audit: no audited commit; pass --current-commit")

    has_sha = "sha256" in columns
    rejected: list[tuple[str, list[str]]] = []
    met = 0
    for row in rows:
        problems = audit_row(
            row,
            evidence_root=evidence_root,
            mgmt_root=mgmt_root,
            repo=repo,
            current=current,
            has_sha_column=has_sha,
        )
        state = row.get("state", "").strip().upper()
        if state in MET_STATES and not problems:
            met += 1
        if problems:
            rejected.append((row.get("gate", "(no gate)"), problems))
    return current, len(rows), met, rejected


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--board", required=True, help="board markdown, mgmt-relative")
    parser.add_argument("--evidence", required=True, help="evidence root, mgmt-relative")
    parser.add_argument("--repo", default=str(PRODUCT_ROOT), help="product git checkout")
    parser.add_argument("--mgmt-root", default=None, help="management checkout")
    parser.add_argument("--current-commit", default=None, help="audited product commit")
    args = parser.parse_args(argv)

    repo = Path(args.repo).resolve()
    mgmt_root = (
        Path(args.mgmt_root).expanduser().resolve()
        if args.mgmt_root
        else mgmt.resolve_root(repo)
    )
    if not mgmt_root.is_dir():
        raise SystemExit(
            f"gate-audit: management root {mgmt_root} is not a directory; "
            "set RAVEN_MGMT_ROOT or pass --mgmt-root"
        )

    board_path = resolve_under(mgmt_root, args.board)
    evidence_root = resolve_under(mgmt_root, args.evidence)
    if not board_path.is_file():
        raise SystemExit(f"gate-audit: board {board_path} does not exist")
    if not evidence_root.is_dir():
        raise SystemExit(f"gate-audit: evidence root {evidence_root} does not exist")

    current, total, met, rejected = audit(
        board_path, evidence_root, mgmt_root, repo, args.current_commit
    )
    if rejected:
        for gate, problems in rejected:
            for problem in problems:
                print(f"REJECT {gate}: {problem}", file=sys.stderr)
        print(
            f"gate-audit: FAIL ({len(rejected)}/{total} rows rejected at {current})",
            file=sys.stderr,
        )
        return 1
    print(
        f"gate-audit: PASS ({met} MET, {total - met} non-MET, {total} rows at {current})"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
