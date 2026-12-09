#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S909: build the 0.1.0-ufs image pair for the selected architecture and prove the staged
# `/bin` slice is the dynamic loader-backed userland the release image promises. The case
# `image` is the ESP this script writes; the writable UFS2 root is copied to the fixed
# `build/qtest/s909-boot-both-arches-root.img` path the case attaches as the second disk.
#
# `cargo xtask image` itself verifies the dynamic loader pair in the UFS root and refuses a
# missing `libc.so.1`/`ld-elf.so.1`; this script additionally checks the exact host artifacts
# the profile packs into `/bin`, so a profile that silently stages a static tool fails here
# before QEMU starts.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd -P)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
    x86_64) console=ttyS0 ;;
    aarch64) console=ttyAMA0 ;;
    *)
        echo "s909-boot-both-arches: unsupported arch: $arch" >&2
        exit 2
        ;;
esac

esp=build/qtest/s909-boot-both-arches-esp.img
disk=build/qtest/s909-boot-both-arches-root.img
mkdir -p build/qtest

cargo xtask image \
    --arch "$arch" \
    --profile 0.1.0-ufs \
    --cmdline "console=$console loglevel=info" \
    --output "$esp"

source_disk=build/$arch/0.1.0-ufs-root.img
if [ ! -f "$source_disk" ]; then
    echo "s909-boot-both-arches: missing UFS root $source_disk" >&2
    exit 1
fi
cp "$source_disk" "$disk"

readelf=${READELF:-readelf}
if ! command -v "$readelf" >/dev/null 2>&1; then
    echo "s909-boot-both-arches: readelf not found" >&2
    exit 1
fi

fail() {
    echo "s909-boot-both-arches: $*" >&2
    exit 1
}

check_dynamic() {
    label=$1
    binary=$2
    if [ ! -f "$binary" ]; then
        fail "missing $label at $binary"
    fi
    if ! "$readelf" -h "$binary" | grep -q 'Type:[[:space:]]*DYN'; then
        fail "$label is not a dynamic PIE"
    fi
    if ! "$readelf" -l "$binary" | grep -q 'Requesting program interpreter: /libexec/ld-elf.so.1'; then
        fail "$label has the wrong PT_INTERP"
    fi
    if ! "$readelf" -d "$binary" | grep -q 'NEEDED.*libc\.so\.1'; then
        fail "$label has no DT_NEEDED libc.so.1"
    fi
    echo "s909-boot-both-arches: $label dynamic ok"
}

check_dynamic brush "build/$arch/brush"
check_dynamic uname "build/$arch/user/raven-uname"
check_dynamic ls "build/$arch/uutils/ls"
check_dynamic cat "build/$arch/uutils/cat"
check_dynamic date "build/$arch/uutils/date"
check_dynamic hostname "build/$arch/uutils/hostname"

for staged in "build/$arch/libc.so.1" "build/$arch/ld-elf.so.1"; do
    if [ ! -f "$staged" ]; then
        fail "missing dynamic runtime $staged"
    fi
done

echo "s909-boot-both-arches-stage: ready arch=$arch"
