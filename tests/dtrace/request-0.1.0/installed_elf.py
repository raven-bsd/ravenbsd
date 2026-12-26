#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Audit actual ESP/initfs and UFS files, never build-staging substitutes."""
import argparse
import hashlib
import json
from pathlib import Path
import re
import struct
import subprocess
import sys

sys.dont_write_bytecode = True
from acceptance import ROOT, require, sha
from release_boot import esp_offset


def elf(path, data, arch):
    if not data.startswith(b"\x7fELF"):
        return None
    require(data[4:6] == b"\x02\x01", f"{path}: not ELF64 little endian")
    etype, machine = struct.unpack_from("<HH", data, 16)
    require(machine == (62 if arch == "x86_64" else 183), f"{path}: wrong machine")
    phoff = struct.unpack_from("<Q", data, 32)[0]
    stride, count = struct.unpack_from("<HH", data, 54)
    require(stride == 56 and phoff + stride * count <= len(data), f"{path}: program headers")
    headers = [struct.unpack_from("<IIQQQQQQ", data, phoff + i * stride) for i in range(count)]
    interp, needed, dynamic = None, [], []
    for kind, flags, offset, va, pa, size, memsz, align in headers:
        require(offset + size <= len(data), f"{path}: truncated segment")
        if kind == 3:
            interp = data[offset:offset + size].rstrip(b"\0").decode()
        if kind == 2:
            require(size % 16 == 0, f"{path}: dynamic entry stride")
            dynamic = [struct.unpack_from("<QQ", data, i) for i in range(offset, offset + size, 16)]
    table_va = next((value for tag, value in dynamic if tag == 5), None)
    if table_va is not None:
        table = next((offset + table_va - va for kind, flags, offset, va, pa, size, memsz, align
                      in headers if kind == 1 and va <= table_va < va + size), None)
        require(table is not None, f"{path}: unmapped dynamic string table")
        for tag, value in dynamic:
            if tag == 1:
                start = table + value
                needed.append(data[start:data.index(b"\0", start)].decode())
    require(not any(tag == 22 or tag == 30 and value & 4 for tag, value in dynamic),
            f"{path}: TEXTREL")
    if path == "/init":
        require(interp is None, "/init must not request an interpreter")
        category = "required-static-first-init"
    elif path == "/usr/libexec/ld-elf.so.1":
        require(interp is None and dynamic, "invalid self-bootstrapping loader")
        category = "self-bootstrapping-dynamic-loader"
    elif interp == "/usr/libexec/ld-elf.so.1":
        require(etype == 3 and "libc.so.1" in needed, f"{path}: invalid dynamic application")
        category = "dynamic-application"
    elif etype == 3 and dynamic and path.startswith("/lib/"):
        category = "shared-library"
    else:
        raise ValueError(f"{path}: unexpected static or unsupported ELF")
    return {"path": path, "category": category, "bytes": len(data),
            "sha256": hashlib.sha256(data).hexdigest(), "interpreter": interp, "needed": needed}


def require_cli(records, filesystem):
    matches = [r for r in records if r["filesystem"] == filesystem and r["path"] == "/bin/dtrace"]
    require(len(matches) == 1 and matches[0]["category"] == "dynamic-application"
            and matches[0]["mode"] == 0o755, f"{filesystem}: missing executable dynamic dtrace")


def audit(arch, image, disk=None):
    data = subprocess.check_output([
        "mtype", "-i", f"{image}@@{esp_offset(image)}", "::/raven/initfs.img"], timeout=10)
    require(data[:8] == b"RAVENFS1", "invalid installed initfs")
    count, stride = struct.unpack_from("<II", data, 16)
    names = struct.unpack_from("<Q", data, 24)[0]
    records = []
    for index in range(count):
        entry = 64 + index * stride
        no, nl = struct.unpack_from("<II", data, entry)
        start, size, mode = struct.unpack_from("<QQI", data, entry + 8)
        path = data[names + no:names + no + nl].decode(errors="surrogateescape")
        record = elf(path, data[start:start + size], arch)
        if record:
            records.append({"filesystem": "boot-initfs", "mode": mode, **record})
    if disk is not None:
        tool = [str(ROOT / "target/debug/ufs-inject"), "--offset", "17408", str(disk)]
        def command(*args):
            return subprocess.check_output(tool + list(args), timeout=10)
        pending = ["/"]
        while pending:
            path = pending.pop()
            info = command("stat", "--no-follow", path).decode()
            if info.startswith(("dir ", "directory ")):
                pending.extend(path.rstrip("/") + "/" + name for name in
                               command("list", path).decode().splitlines() if name not in (".", ".."))
            elif info.startswith("file "):
                record = elf(path, command("cat", path), arch)
                if record:
                    mode = re.search(r"\bmode=(0o[0-7]+)\b", info)
                    require(mode is not None, f"{path}: missing installed file mode")
                    records.append({"filesystem": "ufs-root", "mode": int(mode[1], 8), **record})
        require_cli(records, "ufs-root")
    else:
        require_cli(records, "boot-initfs")
    counts = {}
    for record in records:
        key = record["filesystem"] + ":" + record["category"]
        counts[key] = counts.get(key, 0) + 1
    return {"arch": arch, "result": "PASS", "candidate": subprocess.check_output(
        ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
        "image": str(image), "esp_sha256": sha(image),
        "root_disk": str(disk) if disk is not None else None,
        "root_sha256": sha(disk) if disk is not None else None,
        "boot_initfs_sha256": hashlib.sha256(data).hexdigest(), "counts": counts, "elf_files": records}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--arch", required=True, choices=("x86_64", "aarch64"))
    parser.add_argument("--image", required=True, type=Path)
    parser.add_argument("--root-disk", type=Path)
    parser.add_argument("--out", required=True, type=Path)
    args = parser.parse_args()
    result = audit(args.arch, args.image.resolve(), args.root_disk.resolve() if args.root_disk else None)
    with args.out.open("x") as stream:
        json.dump(result, stream, indent=2)
        stream.write("\n")
    print(args.arch, json.dumps(result["counts"]), "PASS")


if __name__ == "__main__":
    main()
