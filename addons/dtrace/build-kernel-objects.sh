#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

set -eu
if [ "$#" -ne 2 ]; then
    echo "usage: $0 ARCH OUTPUT_DIR" >&2
    exit 2
fi

target=$1-unknown-none
out=$2
case "$1" in
    x86_64) set -- -mno-red-zone ;;
    aarch64) set -- -mgeneral-regs-only -mno-outline-atomics ;;
    *) echo "unsupported architecture: $1" >&2; exit 2 ;;
esac
here=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
compat=$here/compat/kernel
engine=$here/freebsd/sys/cddl/contrib/opensolaris/uts/common/dtrace
mkdir -p "$out"

for unit in "$engine/dtrace_xoroshiro128_plus.c" "$compat/atomic.c"; do
    "${CC:-clang}" --target="$target" "$@" -std=c11 -O2 -ffreestanding -fPIE \
        -fno-stack-protector -fno-unwind-tables -fno-asynchronous-unwind-tables \
        -Werror=atomic-alignment -I"$compat" -c "$unit" -o "$out/$(basename "$unit" .c).o"
done
