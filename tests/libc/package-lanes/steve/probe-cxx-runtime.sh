#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Probe the target C++ runtime capability. A C++ package can only be built
# when the sysroot has a target C++ runtime archive (libstdc++/libc++) and a
# target C++ header directory, and the libcxx/compiler-rt world rows are real
# inputs rather than PLACEHOLDER.
#
# K600_CXX_EXPECT=gap       (default) passe when the capability is absent
# K600_CXX_EXPECT=runtime   passe only when a target runtime/headers exist
# K600_CXX_FAKE_RUNTIME=1   injects a fake runtime path to test the probe

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd -P)
sysroot=${K600_SYSROOT:-$root/build/x86_64/sysroot}

runtime=$(find "$sysroot/usr/lib" "$sysroot/usr/lib64" -maxdepth 1 \
    \( -name 'libstdc++*' -o -name 'libc++*' \) 2>/dev/null | sort || true)
headers=$(find "$sysroot/usr/include" -maxdepth 1 -type d \
    \( -name c++ -o -name v1 \) 2>/dev/null | sort || true)
if [ "${K600_CXX_FAKE_RUNTIME:-0}" = 1 ]; then
    runtime=/k600/fake/libstdc++.a
fi

libcxx=$(sed -n '/^name = "libcxx"$/,/^$/p' "$root/libc/ravenlibc/world.toml" |
    grep -m1 'version = ' || true)
compiler_rt=$(sed -n '/^name = "compiler-rt"$/,/^$/p' "$root/libc/ravenlibc/world.toml" |
    grep -m1 'version = ' || true)

printf 'probe-cxx-runtime: sysroot=%s\n' "$sysroot"
printf 'probe-cxx-runtime: runtime=[%s] headers=[%s]\n' \
    "${runtime:-none}" "${headers:-none}"
printf 'probe-cxx-runtime: libcxx=%s\n' "${libcxx:-missing}"
printf 'probe-cxx-runtime: compiler-rt=%s\n' "${compiler_rt:-missing}"

case "${K600_CXX_EXPECT:-gap}" in
gap)
    if [ -n "$runtime" ] || [ -n "$headers" ]; then
        echo "probe-cxx-runtime: FAILED: a target C++ runtime or header set is present"
        exit 1
    fi
    if ! printf '%s\n%s\n' "$libcxx" "$compiler_rt" | grep -q PLACEHOLDER; then
        echo "probe-cxx-runtime: FAILED: libcxx/compiler-rt are no longer placeholders"
        exit 1
    fi
    echo "probe-cxx-runtime: gap verified: no target C++ runtime or headers; libcxx and compiler-rt are placeholders"
    ;;
runtime)
    if [ -n "$runtime" ] && [ -n "$headers" ]; then
        echo "probe-cxx-runtime: target C++ runtime and headers are present"
        exit 0
    fi
    echo "probe-cxx-runtime: FAILED: no target C++ runtime is present, so the runtime hypothesis is false"
    exit 1
    ;;
*)
    echo "probe-cxx-runtime: usage: K600_CXX_EXPECT=gap|runtime" >&2
    exit 2
    ;;
esac
