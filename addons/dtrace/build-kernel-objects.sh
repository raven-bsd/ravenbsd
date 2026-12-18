#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

set -eu
if [ "$#" -ne 2 ]; then
    echo "usage: $0 ARCH OUTPUT_DIR" >&2
    exit 2
fi

case "$1" in
    x86_64) cpu_flag=-mno-red-zone ;;
    aarch64) cpu_flag=-mgeneral-regs-only ;;
    *) echo "unsupported architecture: $1" >&2; exit 2 ;;
esac
target=$1-unknown-none
out=$2
here=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
engine=$here/freebsd/sys/cddl/contrib/opensolaris/uts/common/dtrace
mkdir -p "$out"

# Build the DIF rand() backend for linking into a signed kernel module.
"${CC:-clang}" --target="$target" "$cpu_flag" -std=c11 -O2 -ffreestanding -fPIE \
    -fno-stack-protector -fno-unwind-tables -fno-asynchronous-unwind-tables \
    -I"$here/compat/kernel" -c "$engine/dtrace_xoroshiro128_plus.c" \
    -o "$out/dtrace_xoroshiro128_plus.o"
