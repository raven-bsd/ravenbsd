#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Run the P4-HOST-SD QEMU proof.

The case boots the devd-test profile with QEMU's sdhci-pci at PCI 00:04.0 and
an sd-card backed by build/fixtures/freebsd-host/disk.img.  The unmodified
FreeBSD sdhci/sdhci_pci driver runs in /sbin/freebsd-host, probes, reads block
0, writes block 1 and reads it back.  After the guest exits, this runner also
checks the backing image so the write is proven to have reached the device.
"""

import argparse
import hashlib
import os
import subprocess
import sys

CASE = "freebsd-host-sd"
TIMEOUT_SECONDS = 900
BLOCK = 512
EXPECTED_BLOCK1 = bytes((i * 13 + 9) & 0xFF for i in range(BLOCK))


def verify_image(path: str) -> bool:
    with open(path, "rb") as handle:
        data = handle.read(BLOCK * 2)
    if len(data) < BLOCK * 2:
        print(f"freebsd-host-sd: image too short: {len(data)}", file=sys.stderr)
        return False
    block1 = data[BLOCK:BLOCK * 2]
    digest = hashlib.sha256(block1).hexdigest()
    if block1 != EXPECTED_BLOCK1:
        print(
            f"freebsd-host-sd: image block1 mismatch sha256={digest}",
            file=sys.stderr,
        )
        return False
    print(f"freebsd-host-sd: image block1 verified sha256={digest}")
    return True


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--accel", default="tcg", choices=["tcg", "kvm"])
    args = parser.parse_args()

    if args.accel != "tcg":
        print("freebsd-host-sd: the case is pinned to TCG", file=sys.stderr)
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
        print(f"freebsd-host-sd: TIMEOUT after {TIMEOUT_SECONDS}s", file=sys.stderr)
        return 124
    if completed.returncode != 0:
        return completed.returncode
    image = os.path.join(root, "build", "fixtures", "freebsd-host", "disk.img")
    if not verify_image(image):
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
