#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-137 regression test: the release image's static OpenSSH binaries must link a
# libcrypto built with the current 224-byte `struct stat`. `get_random_device` in
# rand_unix.c fstats into a local `struct stat`; with the old 128-byte musl layout the
# frame is `subq $160` and the buffer sits at `rbp-144`, so the 224-byte libc `fstat`
# record overwrites the saved frame and the one-shot returns through a zeroed address
# (rip=0, last_syscall=102). The fixed build reserves `subq $256` and uses `rbp-240`.
#
# Usage: ROOT_IMG=<raw UFS image> sh tests/boot/0.1.0-ufs-ssh/stat-abi.sh [offset]
# Exit 0 only when every checked binary uses the 224-byte record.

set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
root=$(CDPATH= cd -- "$here/../../.." && pwd -P)
img=${ROOT_IMG:?set ROOT_IMG to the raw UFS root image}
offset=${1:-17408}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

inject=$root/target/debug/ufs-inject
if [ ! -x "$inject" ]; then
    (cd "$root" && cargo build -q -p ufs-inject)
fi

dump=${LLVM_OBJDUMP:-llvm-objdump}
command -v "$dump" >/dev/null 2>&1 || {
    echo "stat-abi: $dump is required" >&2
    exit 2
}
command -v nm >/dev/null 2>&1 || {
    echo "stat-abi: nm is required" >&2
    exit 2
}

status=0
for binary in /bin/ssh-keygen /sbin/sshd; do
    "$inject" --offset "$offset" "$img" cat "$binary" > "$work/image" 2>/dev/null || {
        echo "stat-abi: cannot read $binary from $img" >&2
        status=1
        continue
    }
    address=$(nm -n "$work/image" | awk '/ get_random_device$/{print $1; exit}')
    if [ -z "$address" ]; then
        echo "stat-abi: $binary has no get_random_device" >&2
        status=1
        continue
    fi
    text=$("$dump" -d --start-address="0x$address" \
        --stop-address=$((0x$address + 0x120)) "$work/image")
    if echo "$text" | grep -q 'leaq.*-240(%rbp), %rsi'; then
        echo "stat-abi: $binary 224-byte struct stat (ok)"
    else
        echo "stat-abi: $binary does not use the 224-byte struct stat" >&2
        echo "$text" | grep -E 'subq|leaq.*%rbp|callq.*fstat' | head -4 >&2
        status=1
    fi
done
exit "$status"
