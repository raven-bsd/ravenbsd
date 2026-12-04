#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Run the P4-RUMP self-test QEMU proof.

The case boots the devd-test profile with QEMU's edu device.  devd matches the
function, transfers BAR0, the configuration page and the legacy IRQ to
/sbin/rump-host, and the host attaches the stub NetBSD driver, reads the
device ID and takes one interrupt.  After the guest exits this runner verifies
the add-on package: every manifest input/file hash, the donor revision, and
that the host is a static ET_EXEC with no PT_INTERP (no base link).
"""

import argparse
import hashlib
import json
import os
import struct
import subprocess
import sys

CASE = "rump-host-self-test"
TIMEOUT_SECONDS = 900
PACKAGE = "rump-host"
SCHEMA = "ravenbsd-host-build/1"


def sha256(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def verify_manifest(root: str) -> bool:
    out = os.path.join(root, "build", "rump-host")
    manifest_path = os.path.join(out, "manifest.json")
    try:
        with open(manifest_path, "r", encoding="utf-8") as handle:
            manifest = json.load(handle)
    except OSError as error:
        print(f"rump-host: manifest unreadable: {error}", file=sys.stderr)
        return False
    if manifest.get("schema") != SCHEMA or manifest.get("package") != PACKAGE:
        print("rump-host: manifest schema/package mismatch", file=sys.stderr)
        return False
    donor = manifest.get("donor", {})
    if donor.get("project") != "netbsd" or len(donor.get("revision", "")) != 40:
        print("rump-host: manifest donor record is invalid", file=sys.stderr)
        return False
    donor_root = os.path.join(root, donor.get("path", ""))
    inputs = manifest.get("inputs") or []
    files = manifest.get("files") or []
    if not inputs or not files:
        print("rump-host: manifest has no inputs/files", file=sys.stderr)
        return False
    for item in inputs:
        base = donor_root if item.get("source") == "donor" else root
        path = os.path.join(base, item["path"])
        if not os.path.isfile(path) or sha256(path) != item["sha256"]:
            print(f"rump-host: input hash mismatch: {item['path']}", file=sys.stderr)
            return False
    for item in files:
        path = os.path.join(out, item["path"])
        if not os.path.isfile(path) or sha256(path) != item["sha256"]:
            print(f"rump-host: file hash mismatch: {item['path']}", file=sys.stderr)
            return False
    print(f"rump-host: manifest ok inputs={len(inputs)} files={len(files)}")
    return True


def verify_static_exec(root: str) -> bool:
    path = os.path.join(root, "build", "rump-host", "bin", "rump-host")
    with open(path, "rb") as handle:
        data = handle.read()
    if data[:4] != b"\x7fELF" or data[4:5] != b"\x02":
        print("rump-host: host is not an ELF64 binary", file=sys.stderr)
        return False
    e_type = struct.unpack_from("<H", data, 16)[0]
    if e_type != 2:
        print(f"rump-host: host e_type={e_type}, not ET_EXEC", file=sys.stderr)
        return False
    e_phoff = struct.unpack_from("<Q", data, 32)[0]
    e_phentsize = struct.unpack_from("<H", data, 54)[0]
    e_phnum = struct.unpack_from("<H", data, 56)[0]
    for index in range(e_phnum):
        offset = e_phoff + index * e_phentsize
        p_type = struct.unpack_from("<I", data, offset)[0]
        if p_type == 3:
            print("rump-host: host has PT_INTERP (not a separate static add-on)",
                  file=sys.stderr)
            return False
    print(f"rump-host: host is static ET_EXEC program_headers={e_phnum}")
    return True


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", default="self-test", choices=["self-test"])
    parser.add_argument("--accel", default="tcg", choices=["tcg", "kvm"])
    args = parser.parse_args()

    if args.accel != "tcg":
        print("rump-host: the self-test case is pinned to TCG", file=sys.stderr)
        return 2

    root = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
    env = dict(os.environ)
    env["RAVEN_QT_ARCH"] = "x86_64"
    command = ["cargo", "xtask", "qtest", "--case", CASE, "--arch", "x86_64"]
    try:
        completed = subprocess.run(
            command,
            cwd=root,
            env=env,
            timeout=TIMEOUT_SECONDS,
            check=False,
        )
    except subprocess.TimeoutExpired:
        print(f"rump-host: TIMEOUT after {TIMEOUT_SECONDS}s", file=sys.stderr)
        return 124
    if completed.returncode != 0:
        return completed.returncode
    if not verify_manifest(root):
        return 1
    if not verify_static_exec(root):
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
