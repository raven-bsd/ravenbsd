#!/usr/bin/env python3
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
"""Create the NetBSD 10.2 WAPBL clean/dirty fixtures on a real NetBSD guest.

The ISO must be the NetBSD 10.2 amd64 image with its boot.cfg serial console enabled
(`consdev=com0,115200`, single-user default).  The guest creates the UFS2/WAPBL filesystem,
writes the deterministic tree, prints the manifest, and for the dirty image is killed with
SIGKILL in the middle of a journaled write (no sync, no umount).
"""
import argparse
import os
import re
import signal
import subprocess
import sys

import pexpect

MANIFEST = r"""find /mnt -print | sort | while read p; do t=$(stat -f '%HT' "$p"); case "$t" in 'Regular File') ty=file; h=$(sha256 -q "$p");; 'Directory') ty=dir; h=-;; 'Symbolic Link') ty=symlink; h=-;; 'Fifo File'|'Fifo'|'FIFO'|'fifo') ty=fifo; h=-;; *) ty=other; h=-;; esac; m=$(stat -f '%Lp' "$p"); m=$(printf '%04o' "$((0$m))"); if [ "$ty" = symlink ]; then tg=$(readlink "$p"); else tg=-; fi; if [ "$ty" = dir ]; then sz=-; else sz=$(stat -f '%z' "$p"); fi; r=${p#/mnt}; [ -z "$r" ] && r=/; echo "$r|$ty|$m|$(stat -f '%u' "$p")|$(stat -f '%g' "$p")|$sz|$h|$tg|$(stat -f '%l' "$p")"; done > /tmp/manifest"""
LINES = re.compile(r"^/[^|]*\|(?:file|dir|symlink|fifo|other)\|[0-9]{4}\|\d+\|\d+\|[^|]*\|[^|]*\|[^|]*\|\d+$")


def boot(iso, disk, logpath):
    cmd = ["qemu-system-x86_64", "-enable-kvm", "-cpu", "host", "-m", "1024",
           "-display", "none", "-serial", "stdio", "-monitor", "none", "-no-reboot",
           "-cdrom", iso, "-boot", "d", "-drive", "file=%s,format=raw,if=ide" % disk]
    log = open(logpath, "w")
    child = pexpect.spawn(cmd[0], cmd[1:], timeout=300, encoding="utf-8",
                          codec_errors="replace")
    child.logfile = log
    child.expect(r"(?i)Enter pathname of shell", timeout=120)
    child.sendline("")
    child.expect(r"# ", timeout=30)
    return child, log


def run(child, line, marker):
    child.sendline(line + "; echo %s$?" % marker)
    child.expect(marker + r"(\d+)", timeout=180)


def halt(child):
    try:
        child.sendline("halt -p")
        child.expect(pexpect.EOF, timeout=30)
    except Exception:
        pass
    child.close(force=True)


def make_clean(iso, out):
    disk = os.path.join(out, "clean.img")
    subprocess.run(["truncate", "-s", "32M", disk], check=True)
    logpath = os.path.join(out, "creation-clean.log")
    child, log = boot(iso, disk, logpath)
    try:
        run(child, "mount -t tmpfs tmpfs /tmp", "__B69_T")
        run(child, "newfs -O 2 -b 4096 -f 512 /dev/rwd0a", "__B69_N")
        run(child, "mount -o log /dev/wd0a /mnt", "__B69_M")
        for command in (
            "mkdir /mnt/dir /mnt/emptydir",
            "printf 'hello from NetBSD\\n' > /mnt/file1",
            "chmod 640 /mnt/file1",
            "printf 'second file in dir\\n' > /mnt/dir/file2",
            "chmod 600 /mnt/dir/file2",
            "dd if=/dev/zero of=/mnt/big bs=4096 count=3 2>/dev/null",
            "chmod 644 /mnt/big",
            "ln /mnt/file1 /mnt/hard",
            "ln -s file1 /mnt/link",
            "mkfifo /mnt/fifo",
            "sync",
            MANIFEST,
            "cat /tmp/manifest",
        ):
            run(child, command, "__B69_C")
        run(child, "umount /mnt", "__B69_U")
        run(child, "fsck_ffs -n /dev/rwd0a", "__B69_F")
        run(child, "dumpfs /dev/rwd0a", "__B69_D")
    finally:
        halt(child)
        log.close()
    return disk, logpath


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--iso", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    os.makedirs(args.out, exist_ok=True)
    clean, _ = make_clean(args.iso, args.out)
    logpath = os.path.join(args.out, "creation-dirty.log")
    dirty = os.path.join(args.out, "dirty.img")
    subprocess.run(["cp", clean, dirty], check=True)
    child, log = boot(args.iso, dirty, logpath)
    try:
        run(child, "mount -t tmpfs tmpfs /tmp", "__B69_T")
        run(child, "mount -o log /dev/wd0a /mnt", "__B69_M")
        run(child, "dd if=/dev/zero of=/mnt/dirty bs=65536 count=16 2>/dev/null", "__B69_W")
        run(child, "mkdir /mnt/dirtydir", "__B69_D")
        run(child, "echo interrupted-transaction > /mnt/dirtydir/note", "__B69_E")
        run(child, "sleep 1", "__B69_S")
    finally:
        os.kill(child.pid, signal.SIGKILL)
        child.close(force=True)
        log.close()
    print("created %s and %s" % (clean, dirty))
    return 0


if __name__ == "__main__":
    sys.exit(main())
