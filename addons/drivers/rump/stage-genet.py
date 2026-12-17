#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Stage the explicit upstream component closure, retaining source and notices."""
import hashlib
import json
import pathlib
import shutil
import sys

donor, out = map(pathlib.Path, sys.argv[1:])
recipe = pathlib.Path(__file__).with_name("genet-sources.list")
rows = []
for line in recipe.read_text().splitlines():
    if not line or line.startswith("#"):
        continue
    relative = pathlib.PurePosixPath(line)
    if relative.is_absolute() or ".." in relative.parts or relative.parts[0] != "sys":
        raise SystemExit(f"invalid donor path: {line}")
    source = donor / relative
    target = (out / "src" / "genet" / relative.name if source.suffix == ".c"
              else out / "include" / pathlib.Path(*relative.parts[1:]))
    target.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, target)
    # Keep whole source alongside the distributed notices, not an abbreviated licence.
    notice = out / "licenses" / "netbsd" / relative
    notice.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, notice)
    rows.append({"path": line, "sha256": hashlib.sha256(source.read_bytes()).hexdigest()})
(out / "genet-inputs.json").write_text(json.dumps(rows, indent=2) + "\n")
