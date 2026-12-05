#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Reconcile the release gate board against its recorded evidence.

S862: a gate may not be advertised as passing by hand. Every board row names a
commit, the exact command, the durable artifact and an owner. For `PASS` and
`FAIL` the artifact is a JSON manifest that records the same commit and the
command's exit status; `PASS` additionally requires exit 0 and, when a product
repository is supplied, a commit that is an ancestor of `origin/master`. A
branch-only or wrong-commit artifact is therefore rejected instead of believed.

The board is deliberately plain Markdown so it reads as a document and the
checker stays small.
"""

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

COLUMNS = ("Gate", "State", "Commit", "Command", "Artifact", "Owner")
STATES = ("PASS", "FAIL", "STALE", "BLOCKED")
COMMIT = re.compile(r"^[0-9a-f]{40}$")


class BoardError(Exception):
    """The board or one of its rows violates the reconciliation contract."""


def split_row(line):
    """Return the cells of one Markdown table row."""
    if not line.startswith("|") or not line.rstrip().endswith("|"):
        raise BoardError("not a table row: %s" % line)
    return [cell.strip() for cell in line.strip().strip("|").split("|")]


def read_board(path):
    """Return the board header and its data rows, ignoring separator rows."""
    lines = Path(path).read_text(encoding="utf-8").splitlines()
    header = None
    rows = []
    for line in lines:
        if not line.startswith("|"):
            continue
        cells = split_row(line)
        if header is None:
            header = cells
            if header != list(COLUMNS):
                raise BoardError("unexpected header: %s" % header)
            continue
        if all(set(cell) <= set("-: ") for cell in cells):
            continue
        rows.append(cells)
    if header is None:
        raise BoardError("no board table found")
    if not rows:
        raise BoardError("board has no gate rows")
    return rows


def load_manifest(path):
    """Return one artifact manifest, or raise when it is not a JSON object."""
    if not path.is_file() or path.is_symlink():
        raise BoardError("artifact is not a regular file: %s" % path)
    if path.stat().st_size == 0:
        raise BoardError("artifact is empty: %s" % path)
    try:
        manifest = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise BoardError("artifact is not a JSON manifest: %s: %s" % (path, error))
    if not isinstance(manifest, dict):
        raise BoardError("artifact manifest is not an object: %s" % path)
    return manifest


def commit_is_ancestor(repo, commit, ref="origin/master"):
    """Return True when `commit` is reachable from `ref` in the repository."""
    try:
        result = subprocess.run(
            ["git", "-C", str(repo), "merge-base", "--is-ancestor", commit, ref],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
        )
    except OSError as error:
        raise BoardError("cannot run git in %s: %s" % (repo, error))
    return result.returncode == 0


def check_row(cells, root, repo=None, candidate=None):
    """Return the errors of one board row."""
    if len(cells) != len(COLUMNS):
        return ["row has %d cells, expected %d: %s" % (len(cells), len(COLUMNS), cells)]
    gate, state, commit, command, artifact, owner = cells
    errors = []
    if not gate:
        errors.append("row has no gate name")
    if state not in STATES:
        errors.append("%s: state `%s` is not one of %s" % (gate, state, STATES))
    if not COMMIT.match(commit):
        errors.append("%s: commit `%s` is not a full 40-hex id" % (gate, commit))
    if not command:
        errors.append("%s: no command recorded" % gate)
    if not artifact:
        errors.append("%s: no artifact recorded" % gate)
    if not owner:
        errors.append("%s: no owner recorded" % gate)
    if errors:
        return errors

    path = (root / artifact).resolve()
    try:
        path.relative_to(Path(root).resolve())
    except ValueError:
        return ["%s: artifact escapes the evidence root: %s" % (gate, artifact)]

    if state in ("STALE", "BLOCKED"):
        if not path.is_file() or path.stat().st_size == 0:
            errors.append("%s: artifact is missing or empty: %s" % (gate, artifact))
        return errors

    try:
        manifest = load_manifest(path)
    except BoardError as error:
        return ["%s: %s" % (gate, error)]
    for field in ("gate", "state", "commit", "command", "exit", "artifacts"):
        if field not in manifest:
            errors.append("%s: manifest has no `%s`" % (gate, field))
    if errors:
        return errors
    if manifest["gate"] != gate:
        errors.append("%s: manifest names gate `%s`" % (gate, manifest["gate"]))
    if manifest["state"] != state:
        errors.append("%s: manifest state `%s` does not match the row" % (gate, manifest["state"]))
    if manifest["commit"] != commit:
        errors.append("%s: manifest commit `%s` does not match the row"
                      % (gate, manifest["commit"]))
    if manifest["command"] != command:
        errors.append("%s: manifest command does not match the row" % gate)
    if state == "PASS" and manifest["exit"] != 0:
        errors.append("%s: PASS row records exit %s" % (gate, manifest["exit"]))
    if state == "FAIL" and manifest["exit"] == 0:
        errors.append("%s: FAIL row records exit 0" % gate)
    if not isinstance(manifest["artifacts"], list) or not manifest["artifacts"]:
        errors.append("%s: manifest lists no evidence artifacts" % gate)
    else:
        for entry in manifest["artifacts"]:
            evidence = (root / entry).resolve()
            if not evidence.is_file() or evidence.stat().st_size == 0:
                errors.append("%s: evidence artifact is missing or empty: %s" % (gate, entry))
    if repo is not None and commit != candidate:
        if not commit_is_ancestor(repo, commit):
            trusted = candidate is not None and commit_is_ancestor(repo, commit, candidate)
            if not trusted:
                errors.append("%s: commit %s is not on origin/master" % (gate, commit))
    return errors


def check_board(board, root, repo=None, candidate=None):
    """Return every reconciliation error for the whole board."""
    errors = []
    for cells in read_board(board):
        errors.extend(check_row(cells, Path(root), repo, candidate))
    return errors


def main(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--board", required=True)
    parser.add_argument("--root", required=True)
    parser.add_argument("--repo")
    parser.add_argument("--candidate", help="the submitted branch tip, not yet on origin/master")
    args = parser.parse_args(argv[1:])
    try:
        errors = check_board(args.board, args.root, Path(args.repo) if args.repo else None,
                             args.candidate)
    except BoardError as error:
        print("release-board: %s" % error, file=sys.stderr)
        return 2
    for error in errors:
        print("release-board: %s" % error, file=sys.stderr)
    if errors:
        return 1
    print("release-board: PASSED")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
