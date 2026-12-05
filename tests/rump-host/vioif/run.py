#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Run the P4-RUMP-DMA vioif QEMU proof.

The case boots the devd-test profile with QEMU's virtio-net-pci at 00:04.0.
devd matches the function, transfers BAR4, the configuration page, the 64 KiB
DMA window and the legacy IRQ to /sbin/rump-host.  The unmodified NetBSD
virtio(9) layer and vioif driver attach, the host sends one ARP request and
asserts the reply; the qtest also asserts the DMA sync trace.  After the guest
exits this runner verifies the add-on package manifest and hashes.
"""

import argparse
import hashlib
import json
import os
import struct
import subprocess
import sys

CASE = "rump-vioif"
TIMEOUT_SECONDS = 300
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
        print(f"rump-vioif: manifest unreadable: {error}", file=sys.stderr)
        return False
    if manifest.get("schema") != SCHEMA or manifest.get("package") != PACKAGE:
        print("rump-vioif: manifest schema/package mismatch", file=sys.stderr)
        return False
    donor = manifest.get("donor", {})
    if donor.get("project") != "netbsd" or len(donor.get("revision", "")) != 40:
        print("rump-vioif: manifest donor record is invalid", file=sys.stderr)
        return False
    donor_root = os.path.join(root, donor.get("path", ""))
    inputs = manifest.get("inputs") or []
    files = manifest.get("files") or []
    names = {item.get("path") for item in inputs}
    for required in (
        "sys/dev/pci/virtio.c",
        "sys/dev/pci/if_vioif.c",
        "sys/dev/pci/virtiovar.h",
        "sys/dev/pci/virtioreg.h",
    ):
        if required not in names:
            print(f"rump-vioif: manifest is missing {required}", file=sys.stderr)
            return False
    if not inputs or not files:
        print("rump-vioif: manifest has no inputs/files", file=sys.stderr)
        return False
    for item in inputs:
        base = donor_root if item.get("source") == "donor" else root
        path = os.path.join(base, item["path"])
        if not os.path.isfile(path) or sha256(path) != item["sha256"]:
            print(f"rump-vioif: input hash mismatch: {item['path']}",
                  file=sys.stderr)
            return False
    for item in files:
        path = os.path.join(out, item["path"])
        if not os.path.isfile(path) or sha256(path) != item["sha256"]:
            print(f"rump-vioif: file hash mismatch: {item['path']}",
                  file=sys.stderr)
            return False
    print(f"rump-vioif: manifest ok inputs={len(inputs)} files={len(files)}")
    return True


def verify_static_exec(root: str) -> bool:
    path = os.path.join(root, "build", "rump-host", "bin", "rump-host")
    with open(path, "rb") as handle:
        data = handle.read()
    if data[:4] != b"\x7fELF" or data[4:5] != b"\x02":
        print("rump-vioif: host is not an ELF64 binary", file=sys.stderr)
        return False
    e_type = struct.unpack_from("<H", data, 16)[0]
    if e_type != 2:
        print(f"rump-vioif: host e_type={e_type}, not ET_EXEC", file=sys.stderr)
        return False
    e_phoff = struct.unpack_from("<Q", data, 32)[0]
    e_phentsize = struct.unpack_from("<H", data, 54)[0]
    e_phnum = struct.unpack_from("<H", data, 56)[0]
    for index in range(e_phnum):
        offset = e_phoff + index * e_phentsize
        p_type = struct.unpack_from("<I", data, offset)[0]
        if p_type == 3:
            print("rump-vioif: host has PT_INTERP (not a separate static "
                  "add-on)", file=sys.stderr)
            return False
    print(f"rump-vioif: host is static ET_EXEC program_headers={e_phnum}")
    return True


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", default="vioif", choices=["vioif"])
    parser.add_argument("--accel", default="tcg", choices=["tcg"])
    args = parser.parse_args()
    del args

    root = os.path.dirname(os.path.dirname(
        os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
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
        print(f"rump-vioif: TIMEOUT after {TIMEOUT_SECONDS}s", file=sys.stderr)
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
