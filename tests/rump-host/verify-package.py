#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
import hashlib
import json
import pathlib
import struct
import subprocess
import sys

root = pathlib.Path(__file__).resolve().parents[2]
package = root / sys.argv[1]
manifest = json.loads((package / "manifest.json").read_text())
donor = root / manifest["donor"]["path"]
digest = lambda path: hashlib.sha256(path.read_bytes()).hexdigest()
toolchain = {pathlib.PurePath(row["path"]).name for row in manifest["inputs"]
             if row["kind"] == "toolchain"}
assert {"libc.a", "libclang_rt.builtins.a", "crt1.o"} <= toolchain, "missing link input hashes"
binary = package / "bin/rump-host"
if "--dynamic" in sys.argv:
    headers = subprocess.check_output(["readelf", "-l", binary], text=True)
    needed = subprocess.check_output(["readelf", "-d", binary], text=True)
    assert "/usr/libexec/ld-elf.so.1" in headers, "missing dynamic interpreter"
    assert "Shared library: [libc.so.1]" in needed, "missing shared libc"
for row in manifest["inputs"]:
    base = donor if row["source"] == "donor" else root
    assert digest(base / row["path"]) == row["sha256"], row["path"]
for row in manifest["files"]:
    assert digest(package / row["path"]) == row["sha256"], row["path"]
if manifest["driver"] == "genet":
    for row in json.loads((package / "genet-inputs.json").read_text()):
        source = pathlib.PurePosixPath(row["path"])
        staged = (package / "src/genet" / source.name if source.suffix == ".c"
                  else package / "include" / pathlib.Path(*source.parts[1:]))
        assert digest(staged) == row["sha256"], staged
        assert digest(package / "licenses/netbsd" / source) == row["sha256"]
elf = binary.read_bytes()
assert struct.unpack_from("<H", elf, 18)[0] == {
    "x86_64": 62, "aarch64": 183,
}[manifest["arch"]]
print(f"package: {manifest['arch']} {manifest['driver']} hashes and donor identity passed")
