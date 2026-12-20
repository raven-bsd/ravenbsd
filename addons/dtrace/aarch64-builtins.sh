#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors

# Clang's AAPCS64 long double helpers take binary128 values in q registers.
# Resolve them before libc.a can supply Rust's soft-float variants.
set -eu
libdir=$("${RUSTC:-rustc}" --print target-libdir --target aarch64-unknown-none)
set -- "$libdir"/libcompiler_builtins-*.rlib
if [ "$#" -ne 1 ] || [ ! -f "$1" ]; then
    echo "Expected one compiler_builtins archive in $libdir; run rustup target add aarch64-unknown-none" >&2
    exit 1
fi
printf '%s\n' "$1"
