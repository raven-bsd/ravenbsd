#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-149: RC1 installed smoke stager. Copies the RC1 extended root disk, injects the
# selected group's suite scripts (with any installed-mode variant from
# tests/packages/scripts/rc1-installed/<suite>/ replacing the group script of the
# same name) into the guest /_suite, and runs the runner in --installed mode
# against the image's own installed paths. The runner is not edited; Run.stage
# returns before fixture staging in --installed mode, so the scripts are injected
# here.
#
# Usage:
#   sh tests/packages/fixtures/rc1-installed/run.sh [--out DIR] [--suite NAME]...
#
# With no --suite every green suite in the K600-149 list runs. Each --suite runs
# only that suite into OUT/<suite>; later invocations reuse the same OUT and
# collect.py then covers only the suites selected in that invocation.
#
# Environment overrides:
#   RC1_ESP, RC1_ROOT, UFS_INJECT, RC1_OFFSET, RC1_SIZE
#
# This script runs every green suite in the K600-149 list and exits non-zero when any row is
# not pass; results.json per suite and rows.tsv are written under --out.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)

esp=${RC1_ESP:-/home/bo/work/ravenos-workspace/minions/stuart/ravenbsd/build/rc1/x86_64/0.1.0-ufs-extended-esp.img}
disk=${RC1_ROOT:-/home/bo/work/ravenos-workspace/minions/stuart/ravenbsd/build/x86_64/0.1.0-ufs-extended-root.img}
out=${K600_149_OUT:-/tmp/opencode/k600-149/installed}
offset=${RC1_OFFSET:-17408}
size=${RC1_SIZE:-268435456}
accel=${RC1_ACCEL:-kvm}
smp=${RC1_SMP:-2}
suites="group-b group-c group-d group-e group-f seed"
selected=""

while [ "$#" -gt 0 ]; do
    case "$1" in
        --out) out=$2; shift 2 ;;
        --suite)
            case " $suites " in
                *" $2 "*) selected="$selected $2" ;;
                *) echo "rc1-installed: unknown suite $2" >&2; exit 2 ;;
            esac
            shift 2
            ;;
        *) echo "rc1-installed: unknown argument $1" >&2; exit 2 ;;
    esac
done

if [ -z "$selected" ]; then
    selected=" $suites"
fi

[ -f "$esp" ] || { echo "rc1-installed: missing ESP $esp" >&2; exit 2; }
[ -f "$disk" ] || { echo "rc1-installed: missing root $disk" >&2; exit 2; }

inject=${UFS_INJECT:-$root/target/debug/ufs-inject}
if [ ! -x "$inject" ]; then
    echo "rc1-installed: building ufs-inject"
    (cd "$root" && cargo build -q -p ufs-inject)
    inject=$root/target/debug/ufs-inject
fi
[ -x "$inject" ] || { echo "rc1-installed: ufs-inject missing" >&2; exit 2; }

mkdir -p "$out"

esp_copy=$out/esp-copy.img
cp "$esp" "$esp_copy"
echo "rc1-installed: esp=$esp sha256=$(sha256sum "$esp" | cut -d' ' -f1)"
echo "rc1-installed: esp copy=$esp_copy"
echo "rc1-installed: root=$disk sha256=$(sha256sum "$disk" | cut -d' ' -f1)"
{
    echo "esp=$esp"
    echo "esp_sha256=$(sha256sum "$esp" | cut -d' ' -f1)"
    echo "root=$disk"
    echo "root_sha256=$(sha256sum "$disk" | cut -d' ' -f1)"
    echo "offset=$offset"
    echo "size=$size"
    echo "accel=$accel"
    echo "smp=$smp"
} > "$out/image.txt"

suite_packages() {
    case $1 in
        group-b) echo "--package brotli --package diffutils --package grep --package libdeflate --package lua --package mbedtls --package pcre2" ;;
        group-c) echo "--package dropbear --package gzip --package mksh --package libtool --package tar --package which" ;;
        group-d) echo "--package expat" ;;
        group-e) echo "--package libgpg-error-libgcrypt" ;;
        group-f) echo "--package cpio --package sed --package yasm" ;;
        seed) echo "--package dash --package grep --package gzip --package sed --package tar" ;;
        *) return 1 ;;
    esac
}

rc=0
for suite in $selected; do
    work=$out/$suite
    rm -rf "$work"
    mkdir -p "$work"
    scratch=$work/root-scratch.img
    echo "rc1-installed: $suite: copying root"
    cp "$disk" "$scratch"
    # An installed-mode variant replaces the group script of the same name: the
    # group scripts resolve a staged build tree from `dirname "$PKG_ROOT"`, which
    # is the image root here. The group scripts belong to K600-142; the
    # rc1-installed variants are owned by this ticket.
    overrides=$root/tests/packages/scripts/rc1-installed/$suite
    for script in "$root/tests/packages/scripts/$suite"/*.sh; do
        [ -f "$script" ] || continue
        name=$(basename "$script")
        if [ -f "$overrides/$name" ]; then
            continue
        fi
        "$inject" --offset "$offset" --size "$size" "$scratch" put "$script" "/_suite/$name" --mode 755 --parents
    done
    for script in "$overrides"/*.sh; do
        [ -f "$script" ] || continue
        name=$(basename "$script")
        "$inject" --offset "$offset" --size "$size" "$scratch" put "$script" "/_suite/$name" --mode 755 --parents
    done
    if ! "$inject" --offset "$offset" --size "$size" "$scratch" check > "$work/fsck.txt" 2>&1; then
        echo "rc1-installed: $suite: fsck failed" >&2
        rc=1
        continue
    fi
    # shellcheck disable=SC2046
    if ! timeout 900 python3 "$root/tests/packages/run.py" --installed --suite "$suite" \
        --accel "$accel" --smp "$smp" --esp "$esp_copy" --disk "$scratch" \
        --out "$work" $(suite_packages "$suite"); then
        rc=1
    fi
    rm -f "$scratch" "$scratch".* 2>/dev/null || true
done

# shellcheck disable=SC2086
python3 "$here/collect.py" "$out" $selected || rc=1
exit "$rc"
