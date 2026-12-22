#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Stage the explicit upstream component closure, retaining source and notices."""
import hashlib
import json
import pathlib
import subprocess
import sys

donor, out = map(pathlib.Path, sys.argv[1:3])
driver = sys.argv[3]
if driver not in ("genet", "bwfm"):
    raise SystemExit(f"unknown source list: {driver}")
recipe = pathlib.Path(__file__).with_name(f"{driver}-sources.list")
revision = sys.argv[4] if len(sys.argv) == 5 else None
rows = []
for line in recipe.read_text().splitlines():
    if not line or line.startswith("#"):
        continue
    relative = pathlib.PurePosixPath(line)
    if relative.is_absolute() or ".." in relative.parts or relative.parts[0] != "sys":
        raise SystemExit(f"invalid donor path: {line}")
    source = donor / relative
    target = (out / "src" / driver / relative.name if source.suffix == ".c"
              else out / "include" / pathlib.Path(*relative.parts[1:]))
    data = (subprocess.check_output(["git", "-C", donor, "cat-file", "blob", f"{revision}:{line}"])
            if revision else source.read_bytes())
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(data)
    # Keep whole source alongside the distributed notices, not an abbreviated licence.
    notice = out / "licenses" / "netbsd" / relative
    notice.parent.mkdir(parents=True, exist_ok=True)
    notice.write_bytes(data)
    row = {"path": line, "sha256": hashlib.sha256(data).hexdigest()}
    if revision:
        row["revision"] = revision
    rows.append(row)
(out / f"{driver}-inputs.json").write_text(json.dumps(rows, indent=2) + "\n")
