#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Host validation for the group A suite against the K600 build tree.

Parses the manifest with the K600-123 runner's own parser, requires exactly the
thirteen group A packages, resolves every explicit `files` entry under the
package `dest/` tree, and requires the three known empty builds to be the only
whole-tree packages that resolve to nothing. Exits non-zero on any mismatch.
"""

from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, "tests/packages")

import run  # noqa: E402  (the runner is the canonical manifest parser)

BUILD_TREE = Path("/media/bo/Rustworx/work/k600-build/x86_64")
SUITE = "tests/packages/suites/group-a.toml"
EXPECTED = [
    "autoconf", "curl", "gmp", "libarchive", "libressl", "lmdb", "mawk",
    "nettle", "patch", "psmisc", "snappy", "unzip", "zip",
]
EMPTY_DEST = ["lmdb", "unzip", "zip"]


def main() -> int:
    packages = run.load_manifest(SUITE)
    names = sorted(package.name for package in packages)
    if names != sorted(EXPECTED):
        raise SystemExit(f"group-a: package set {names} is not the assigned set")

    missing = []
    whole_tree = []
    empty_tree = []
    for package in packages:
        dest = BUILD_TREE / package.name / "dest"
        if package.files:
            missing.extend(
                f"{package.name}/{entry}"
                for entry in package.files
                if not run.os.path.lexists(dest / entry)
            )
            continue
        if any(dest.rglob("*")):
            whole_tree.append(package.name)
        else:
            empty_tree.append(package.name)

    if missing:
        raise SystemExit(f"group-a: listed paths absent from dest/: {missing}")
    if sorted(empty_tree) != sorted(EMPTY_DEST):
        raise SystemExit(f"group-a: empty dest set {empty_tree} is not the known set")
    with_files = sum(1 for package in packages if package.files)
    if with_files + len(whole_tree) + len(empty_tree) != len(EXPECTED):
        raise SystemExit("group-a: package accounting mismatch")

    print(
        f"group-a manifest: {len(packages)} packages; "
        f"{len(whole_tree)} whole-tree entries; all listed dest paths exist; "
        f"empty-dest rows: {', '.join(sorted(empty_tree))}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
