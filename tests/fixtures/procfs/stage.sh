#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the 0.1.0-ufs procfs qtest pair and stage the procps package input.
#
# The harness runs this from the repository root with RAVEN_QT_ARCH set.  It writes the ESP to
# `build/qtest/procfs-esp.img` and the writable UFS root to `build/qtest/procfs-root.img`, the
# two static paths the case files attach.
#
# `PROCFS_PS=1` additionally stages the built K600-APP-9-PROCPS `ps` and its `libproc2` (plus
# the dynamic loader and libc the UFS payload does not carry).  The package binary is read-only
# input from the K600 package lane; it is never rebuilt here.  `K600_PROCFS_PS` and
# `K600_PROCFS_LIBPROC2` override the input paths.
set -eu

arch=${RAVEN_QT_ARCH:-x86_64}
root=$(pwd)
esp=$root/build/qtest/procfs-esp.img
disk=$root/build/qtest/procfs-root.img
mkdir -p "$root/build/qtest"

echo "procfs-stage: image $arch"
case "$arch" in
    aarch64) console=ttyAMA0 ;;
    *) console=ttyS0 ;;
esac
cargo xtask image --arch "$arch" --profile 0.1.0-ufs \
    --cmdline "console=$console loglevel=info log_destination=console" --output "$esp"

source_disk=$root/build/$arch/0.1.0-ufs-root.img
if [ ! -f "$source_disk" ]; then
    echo "procfs-stage: missing $source_disk" >&2
    exit 1
fi
cp "$source_disk" "$disk"

if [ "${PROCFS_PS:-0}" != 1 ]; then
    exit 0
fi

case "$arch" in
    x86_64)
        ps=${K600_PROCFS_PS:-/home/bo/work/ravenos-workspace/ravenbsd-prjmgmt/tickets/evidence/artifacts/K600-APP-9-PROCPS/guest-candidate/group-0/stage-0/procps-ng-ps}
        libproc2=${K600_PROCFS_LIBPROC2:-/home/bo/work/ravenos-workspace/ravenbsd-prjmgmt/tickets/evidence/artifacts/K600-APP-9-PROCPS/guest-candidate/group-0/stage-0/procps-ng-libproc2.so.0}
        ;;
    *)
        # The K600-APP-9 package-lane evidence carries no aarch64 row; its aarch64 build does
        # not link `pidfd_open` yet.  Do not invent the input: the runner skips with 77.
        echo "procfs-stage: no aarch64 procps package input in K600-APP-9 evidence" >&2
        exit 77
        ;;
esac

for path in "$ps" "$libproc2" "$root/build/$arch/sysroot/libexec/ld-elf.so.1" "$root/build/$arch/sysroot/lib/libc.so.1"; do
    if [ ! -f "$path" ]; then
        echo "procfs-stage: missing input $path" >&2
        exit 1
    fi
done

cargo build -q -p ufs-inject
inject=$root/target/debug/ufs-inject
offset=$((34 * 512))
size=268435456

"$inject" --offset "$offset" --size "$size" "$disk" mkdir /libexec --parents
"$inject" --offset "$offset" --size "$size" "$disk" mkdir /lib --parents
"$inject" --offset "$offset" --size "$size" "$disk" mkdir /opt/k600/bin/procps-ng --parents
"$inject" --offset "$offset" --size "$size" "$disk" put \
    "$root/build/$arch/sysroot/libexec/ld-elf.so.1" /libexec/ld-elf.so.1 --mode 0755
"$inject" --offset "$offset" --size "$size" "$disk" put \
    "$root/build/$arch/sysroot/lib/libc.so.1" /lib/libc.so.1 --mode 0755
"$inject" --offset "$offset" --size "$size" "$disk" put \
    "$libproc2" /lib/libproc2.so.0 --mode 0755
"$inject" --offset "$offset" --size "$size" "$disk" put \
    "$ps" /opt/k600/bin/procps-ng/ps --mode 0755
echo "procfs-stage: staged procps package input"
