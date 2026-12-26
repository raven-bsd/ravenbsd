#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K97/S903: verify the dynamic-userland image inputs before QEMU boots them.
#
# Builds the `shell-test` initfs (which is `shell` plus the one-shot svcd config), then checks
# that every staged /bin ELF is a dynamic PIE with PT_INTERP and DT_NEEDED libc.so.1, that /init
# and /sbin stay static, and that libc-link staged the loader and libc. The staged /bin set is
# read back from the image and matched to the host artifact it was packed from, so a static tool
# cannot slip past by not being named in this script.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
while [ $# -gt 0 ]; do
    case "$1" in
        --arch)
            arch=${2:?--arch needs a value}
            shift 2
            ;;
        *)
            echo "dynamic-userland: unknown argument: $1" >&2
            exit 2
            ;;
    esac
done

case "$arch" in
    x86_64) profile=shell-test ;;
    aarch64) profile=pi4-release ;;
    *)
        echo "dynamic-userland: unsupported arch: $arch" >&2
        exit 2
        ;;
esac

out="build/$arch"

cargo xtask initfs --arch "$arch" --profile "$profile" >/dev/null

readelf=${READELF:-readelf}
if ! command -v "$readelf" >/dev/null 2>&1; then
    echo "dynamic-userland: readelf not found" >&2
    exit 1
fi

lsinitfs() {
    cargo run -q -p raven-initfs --features std --example lsinitfs -- "$@"
}

fail() {
    echo "dynamic-userland: $*" >&2
    exit 1
}

check_dynamic_file() {
    label=$1
    binary=$2
    if ! "$readelf" -h "$binary" | grep -q 'Type:[[:space:]]*DYN'; then
        fail "$label is not ET_DYN"
    fi
    if ! "$readelf" -l "$binary" | grep -q 'INTERP'; then
        fail "$label has no PT_INTERP"
    fi
    if ! "$readelf" -l "$binary" | grep -q '/usr/libexec/ld-elf.so.1'; then
        fail "$label has the wrong interpreter"
    fi
    if ! "$readelf" -d "$binary" | grep -q 'NEEDED.*libc\.so\.1'; then
        fail "$label has no DT_NEEDED libc.so.1"
    fi
    if "$readelf" -d "$binary" | grep -q 'TEXTREL'; then
        fail "$label still carries DF_TEXTREL/DT_TEXTREL"
    fi
    echo "dynamic-userland: $label PT_INTERP + DT_NEEDED libc.so.1, no textrel ok"
}

check_static_file() {
    label=$1
    binary=$2
    if "$readelf" -l "$binary" | grep -q 'INTERP'; then
        fail "$label must stay static"
    fi
    echo "dynamic-userland: $label static ok"
}

# Build a CRC index of every host file the initfs can stage. The image records each entry's
# size and CRC-32, so a /bin path resolves to the exact artifact it was packed from even when
# the package name differs from the staged path (`raven-sleep` -> `/usr/bin/sleep`).
image="$out/initfs.img"
probe="$out/dynamic-userland-probe.img"
probe_list="$out/dynamic-userland-probe.txt"
image_list="$out/dynamic-userland-image.txt"
rm -f "$probe" "$probe_list" "$image_list"
trap 'rm -f "$probe" "$probe_list" "$image_list"' EXIT

specs=""
for src in "$out"/user/* "$out"/uutils/*; do
    if [ -f "$src" ]; then
        specs="$specs /probe/${src#"$out"/}=$src"
    fi
done
if [ -f "$out/brush" ]; then
    specs="$specs /probe/brush=$out/brush"
fi
# The spec paths are repository-relative and contain no whitespace; the split is intended.
# shellcheck disable=SC2086
cargo run -q -p raven-initfs --features std --example mkinitfs -- "$probe" $specs >/dev/null
lsinitfs "$image" >"$image_list"
lsinitfs "$probe" >"$probe_list"

while read -r path size _mode crc; do
    case "$path" in
        /usr/bin/*) ;;
        *) continue ;;
    esac
    source=$(awk -v size="$size" -v crc="$crc" \
        '$2 == size && $4 == crc { print $1; exit }' "$probe_list")
    if [ -z "$source" ]; then
        fail "no staged source matches $path"
    fi
    check_dynamic_file "$path" "$out/${source#/probe/}"
done <"$image_list"

check_static_file raven-init "$out/user/raven-init"
check_static_file raven-initfsd "$out/user/raven-initfsd"

for staged in "$out/libc.so.1" "$out/ld-elf.so.1"; do
    if [ ! -f "$staged" ]; then
        fail "missing $staged"
    fi
done
echo "dynamic-userland: staging ok"
