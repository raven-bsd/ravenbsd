#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Boot the NetBSD 10.2 serial installer and check a Raven journaled image.

The guest runs the real NetBSD fsck_ffs -n and dumpfs on the attached image.  A missing
guest, a missing ISO or a non-zero fsck is a failure; there is no skip path.
"""
import argparse
import os
import sys

import pexpect


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--iso", required=True)
    parser.add_argument("--image", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    if not os.path.isfile(args.iso):
        print("guest-check: ISO absent: " + args.iso, file=sys.stderr)
        return 2
    if not os.path.isfile(args.image):
        print("guest-check: image absent: " + args.image, file=sys.stderr)
        return 2
    os.makedirs(args.out, exist_ok=True)
    serial_path = os.path.join(args.out, "serial.log")
    serial = open(serial_path, "w")
    cmd = [
        "qemu-system-x86_64", "-enable-kvm", "-cpu", "host", "-m", "1024",
        "-display", "none", "-serial", "stdio", "-monitor", "none", "-no-reboot",
        "-cdrom", args.iso, "-boot", "d",
        "-drive", "file=%s,format=raw,if=ide" % args.image,
    ]
    child = pexpect.spawn(cmd[0], cmd[1:], timeout=180,
                          encoding="utf-8", codec_errors="replace")
    child.logfile = serial
    status = 1
    fsck = ""
    dumpfs = ""
    try:
        child.expect(r"(?i)Enter pathname of shell", timeout=120)
        child.sendline("")
        child.expect(r"# ", timeout=30)
        child.sendline("mount -t tmpfs tmpfs /tmp; echo __B69_TMPFS$?")
        child.expect(r"__B69_TMPFS0", timeout=30)
        child.sendline("fsck_ffs -n /dev/rwd0a; echo __B69_FSCK$?")
        child.expect(r"__B69_FSCK(\d+)", timeout=120)
        fsck = child.match.group(1)
        child.sendline("dumpfs /dev/rwd0a > /tmp/dump; echo __B69_DUMP$?; cat /tmp/dump")
        child.expect(r"__B69_DUMP0", timeout=120)
        child.sendline("echo __B69_END")
        child.expect(r"__B69_END", timeout=30)
        status = 0 if fsck == "0" else 1
    except Exception as error:  # noqa: BLE001 - the serial log carries the detail
        fsck = "guest-error: %s" % error
        status = 1
    finally:
        try:
            child.sendline("halt -p")
            child.expect(pexpect.EOF, timeout=30)
        except Exception:
            pass
        child.close(force=True)
        serial.close()

    with open(serial_path, encoding="utf-8", errors="replace") as handle:
        text = handle.read().replace("\r", "")
    with open(os.path.join(args.out, "fsck.txt"), "w") as handle:
        for line in text.splitlines():
            if "fsck_ffs" in line or line.startswith("**"):
                handle.write(line + "\n")
    with open(os.path.join(args.out, "dumpfs.txt"), "w") as handle:
        lines = text.splitlines()
        for index, line in enumerate(lines):
            if line.startswith("magic\t19540119"):
                handle.write("\n".join(lines[index:index + 25]) + "\n")
                break
    clean = "** File system is already clean" in text
    with open(os.path.join(args.out, "result.txt"), "w") as handle:
        handle.write("fsck_exit=%s\nclean_marker=%s\n" % (fsck, "yes" if clean else "no"))
    print("guest-check: fsck=%s clean_marker=%s" % (fsck, "yes" if clean else "no"))
    if status != 0 or not clean:
        print("guest-check: FAIL; see " + args.out, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
