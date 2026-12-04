#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build a native LLVM 19.1.7 "build LLVM" for the rustc-cargo package. The
# Debian dfsg rustc tarball strips src/llvm-project, so rustc cannot build its
# own LLVM; this helper uses the pinned llvm-toolchain-19 source, builds an
# X86-only release llvm-config in the lane build tree, and keeps it there as a
# build tool that is never shipped.
#
# Prints the directory that contains llvm-config on success.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
out=${K600_LANE_OUT:-/media/bo/Rustworx/work/k600-build}
packages=${K600_LANE_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
version=19.1.7
tarball=$packages/llvm/llvm-toolchain-19_${version}.orig.tar.xz
prefix=$out/host-llvm/$version
llvm_config=$prefix/bin/llvm-config
jobs=${K600_LLVM_JOBS:-$(nproc 2>/dev/null || echo 4)}

if [ -x "$llvm_config" ] && [ -x "$prefix/bin/FileCheck" ] \
    && [ -x "$prefix/bin/llvm-min-tblgen" ] \
    && [ "$("$llvm_config" --version 2>/dev/null)" = "$version" ]; then
    printf '%s\n' "$prefix/bin"
    exit 0
fi

if [ ! -f "$tarball" ]; then
    printf 'build-llvm: missing source %s\n' "$tarball" >&2
    exit 1
fi

work=$out/host-llvm/build-$version
rm -rf "$work" "$prefix"
mkdir -p "$work" "$out/host-llvm"
tar xf "$tarball" -C "$work" --strip-components=1

cmake -S "$work/llvm" -B "$work/build" -G Ninja \
    -DCMAKE_BUILD_TYPE=Release \
    -DLLVM_TARGETS_TO_BUILD=X86 \
    -DLLVM_INCLUDE_TESTS=OFF \
    -DLLVM_INCLUDE_EXAMPLES=OFF \
    -DLLVM_INCLUDE_BENCHMARKS=OFF \
    -DLLVM_INCLUDE_DOCS=OFF \
    -DLLVM_ENABLE_TERMINFO=OFF \
    -DLLVM_ENABLE_ZLIB=ON \
    -DLLVM_ENABLE_LIBXML2=OFF \
    -DLLVM_ENABLE_BINDINGS=OFF \
    -DLLVM_ENABLE_ZSTD=OFF \
    -DLLVM_INSTALL_UTILS=ON \
    -DCMAKE_INSTALL_PREFIX="$prefix" > "$out/host-llvm/configure-$version.log" 2>&1
ninja -C "$work/build" -j"$jobs" > "$out/host-llvm/build-$version.log" 2>&1
ninja -C "$work/build" install > "$out/host-llvm/install-$version.log" 2>&1
# llvm-min-tblgen is an internal native tool the target build needs; the
# install target does not ship it.
cp "$work/build/bin/llvm-min-tblgen" "$prefix/bin/llvm-min-tblgen"

if [ "$("$llvm_config" --version 2>/dev/null)" != "$version" ]; then
    printf 'build-llvm: %s did not install LLVM %s\n' "$prefix" "$version" >&2
    exit 1
fi

rm -rf "$work"
printf '%s\n' "$prefix/bin"
