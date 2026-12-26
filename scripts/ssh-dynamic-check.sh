#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# B801: assert the dynamic link model of the OpenSSH/OpenSSL add-on.
#
# The release UFS root is dynamic (profiles/0.1.0-ufs.toml), so the add-on binaries
# must be PIE programs with the Raven loader interpreter and shared dependencies,
# and OpenSSL must ship the upstream shared objects. The script fails on the old
# static model: `readelf -d` then has no dynamic section and no NEEDED rows.
#
# Usage:
#   sh scripts/ssh-dynamic-check.sh [--arch x86_64|aarch64] BUILD_DIR
#   sh scripts/ssh-dynamic-check.sh [--arch x86_64] --libs DIR --root DIR BUILD_DIR
#   sh scripts/ssh-dynamic-check.sh [--arch x86_64] --image IMG [--offset N] [--size N] BUILD_DIR
#
# BUILD_DIR is the add-on staging directory (build/ssh/<arch>). --libs is the
# OpenSSL install directory (default build/tls/<arch>/lib). --root checks a staged
# root filesystem's /lib and /libexec entries. --image checks the staged binaries
# and libraries inside a UFS image (the caller supplies the partition offset and
# size, because the GPT geometry is the image builder's contract, not this
# script's). Exit 0 only when every assertion passes.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
arch=x86_64
build_dir=
libs_dir=
root_dir=
image=
offset=0
size=0

PASS=0
FAIL=0

usage() {
    cat <<'EOF'
usage: sh scripts/ssh-dynamic-check.sh [--arch x86_64|aarch64] [--libs DIR]
       [--root DIR] [--image IMG [--offset N] [--size N]] BUILD_DIR
EOF
}

die() {
    echo "ssh-dynamic-check: $*" >&2
    exit 2
}

ok() {
    PASS=$((PASS + 1))
    echo "ok: $*"
}

bad() {
    FAIL=$((FAIL + 1))
    echo "FAIL: $*"
}

while [ $# -gt 0 ]; do
    case "$1" in
        --arch) arch=${2:?--arch needs a value}; shift 2 ;;
        --libs) libs_dir=${2:?--libs needs a value}; shift 2 ;;
        --root) root_dir=${2:?--root needs a value}; shift 2 ;;
        --image) image=${2:?--image needs a value}; shift 2 ;;
        --offset) offset=${2:?--offset needs a value}; shift 2 ;;
        --size) size=${2:?--size needs a value}; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        -*) die "unknown argument $1" ;;
        *) build_dir=$1; shift ;;
    esac
done

case "$arch" in
    x86_64|aarch64) ;;
    *) die "unsupported arch $arch (x86_64 or aarch64)" ;;
esac
[ -n "$build_dir" ] || die "missing BUILD_DIR"
[ -f "$build_dir/bin/sshd" ] || die "missing $build_dir/bin/sshd; run addons/ssh/build.sh first"
[ -z "$libs_dir" ] && libs_dir=$root/build/tls/$arch/lib
command -v readelf >/dev/null 2>&1 || die "readelf is required"

tmp=
cleanup() {
    [ -z "$tmp" ] || rm -rf "$tmp"
}
trap cleanup EXIT INT TERM
tmp=$(mktemp -d "${TMPDIR:-/tmp}/ssh-dynamic.XXXXXX")

# `readelf -d` on a static ELF prints "There is no dynamic section in this file."
dynamic_section() {
    ! readelf -d "$1" 2>/dev/null | grep -q 'There is no dynamic section'
}

needed() {
    readelf -d "$1" 2>/dev/null | grep -q "Shared library: \[$2\]"
}

interpreter() {
    readelf -l "$1" 2>/dev/null | grep -q "Requesting program interpreter: $2"
}

soname() {
    readelf -d "$1" 2>/dev/null | grep -q "Library soname: \[$2\]"
}

check_program() {
    name=$1
    path=$2
    if [ ! -f "$path" ]; then
        bad "$name: $path is missing"
        return
    fi
    if dynamic_section "$path"; then
        ok "$name: dynamic section"
    else
        bad "$name: static ELF (no dynamic section)"
        return
    fi
    if needed "$path" libc.so.1; then
        ok "$name: NEEDED libc.so.1"
    else
        bad "$name: no NEEDED libc.so.1"
    fi
    if needed "$path" libcrypto.so.3; then
        ok "$name: NEEDED libcrypto.so.3"
    else
        bad "$name: no NEEDED libcrypto.so.3"
    fi
    if interpreter "$path" /usr/libexec/ld-elf.so.1; then
        ok "$name: INTERP /usr/libexec/ld-elf.so.1"
    else
        bad "$name: no INTERP /usr/libexec/ld-elf.so.1"
    fi
}

check_library() {
    label=$1
    path=$2
    name=$3
    if [ ! -f "$path" ]; then
        bad "$label: $path is missing"
        return
    fi
    if dynamic_section "$path"; then
        ok "$label: dynamic section"
    else
        bad "$label: static object (no dynamic section)"
    fi
    if soname "$path" "$name"; then
        ok "$label: SONAME $name"
    else
        bad "$label: SONAME is not $name"
    fi
    if needed "$path" libc.so.1; then
        ok "$label: NEEDED libc.so.1"
    else
        bad "$label: no NEEDED libc.so.1"
    fi
    if [ "$name" = libssl.so.3 ]; then
        if needed "$path" libcrypto.so.3; then
            ok "$label: NEEDED libcrypto.so.3"
        else
            bad "$label: no NEEDED libcrypto.so.3"
        fi
    fi
}

# A staged binary read out of a UFS image, so the assertion covers the image
# content and not only the build output. Sets `staged_file` on success.
staged_file=
staged() {
    staged_file=
    if ! ufs-inject --offset "$offset" --size "$size" "$image" cat "$1" \
        > "$tmp/$2" 2>"$tmp/$2.err"; then
        bad "$1: cannot read from $image"
        return 1
    fi
    staged_file=$tmp/$2
}

# OpenSSH links libcrypto only: CHANNELLIBS is `-lcrypto` and libssl is not a
# dependency of ssh, sshd, sshd-session, sshd-auth or ssh-keygen. libssl is
# still built shared for the rest of the add-on set and is asserted below.
for program in bin/ssh bin/sshd bin/ssh-keygen libexec/sshd-session libexec/sshd-auth; do
    check_program "${program##*/}" "$build_dir/$program"
done
check_library libcrypto.so.3 "$libs_dir/libcrypto.so.3" libcrypto.so.3
check_library libssl.so.3 "$libs_dir/libssl.so.3" libssl.so.3

if [ -n "$root_dir" ]; then
    check_library "root libcrypto.so.3" "$root_dir/usr/lib/libcrypto.so.3" libcrypto.so.3
    check_library "root libssl.so.3" "$root_dir/usr/lib/libssl.so.3" libssl.so.3
    if [ -f "$root_dir/usr/lib/libc.so.1" ]; then
        ok "root: /usr/lib/libc.so.1 staged"
    else
        bad "root: /usr/lib/libc.so.1 is not staged"
    fi
    if [ -f "$root_dir/usr/libexec/ld-elf.so.1" ]; then
        ok "root: /usr/libexec/ld-elf.so.1 staged"
    else
        bad "root: /usr/libexec/ld-elf.so.1 is not staged"
    fi
fi

if [ -n "$image" ]; then
    command -v ufs-inject >/dev/null 2>&1 || {
        ufs_inject=$root/target/debug/ufs-inject
        [ -x "$ufs_inject" ] || die "ufs-inject is required for --image"
        mkdir -p "$tmp/bin"
        ln -s "$ufs_inject" "$tmp/bin/ufs-inject"
        PATH="$tmp/bin:$PATH"
        export PATH
    }
    for pair in "/usr/libexec/sshd:sshd" "/usr/bin/ssh:ssh" "/usr/bin/ssh-keygen:ssh-keygen" \
        "/usr/libexec/sshd-session:sshd-session" "/usr/libexec/sshd-auth:sshd-auth"; do
        path=${pair%%:*}
        base=${pair##*:}
        if staged "$path" "$base"; then
            check_program "$base (image)" "$staged_file"
        fi
    done
    for library in libcrypto.so.3 libssl.so.3; do
        if staged "/usr/lib/$library" "$library"; then
            check_library "$library (image)" "$staged_file" "$library"
        fi
    done
    if ufs-inject --offset "$offset" --size "$size" "$image" \
        stat /usr/libexec/ld-elf.so.1 >/dev/null 2>&1; then
        ok "image: /usr/libexec/ld-elf.so.1 staged"
    else
        bad "image: /usr/libexec/ld-elf.so.1 is not staged"
    fi
fi

echo "ssh-dynamic-check: $PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
