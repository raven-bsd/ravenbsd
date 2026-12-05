#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build a native CPython 3.13 "build python" for cross-building the target
# python3 package. CPython 3.13 refuses a build interpreter whose version
# differs from its own, and the host python is 3.10; this helper uses the same
# pinned source tarball as the target package and keeps the interpreter in the
# lane build tree, where it is a build tool and is never shipped.
#
# Inputs come from the lane gate:
#   K647_LANE_OUT       lane build tree (the gate's K647_OUT)
#   K647_LANE_PACKAGES  package source directory (the gate's K647_PACKAGES)
#
# Prints the directory that contains python3.13 on success.
set -eu

out=${K647_LANE_OUT:-/media/bo/Rustworx/work/k647-build}
packages=${K647_LANE_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
version=3.13.5
name=python3.13
tarball=$packages/python3/${name}_${version}.orig.tar.xz
prefix=$out/host-python/$version
python=$prefix/bin/python3.13

if [ -x "$python" ] && "$python" -c 'import sys; sys.exit(0 if sys.version_info[:2] == (3, 13) else 1)' 2>/dev/null; then
    printf '%s\n' "$prefix/bin"
    exit 0
fi

if [ ! -f "$tarball" ]; then
    printf 'build-python: missing source %s\n' "$tarball" >&2
    exit 1
fi

work=$out/host-python/build-$version
rm -rf "$work"
mkdir -p "$work" "$out/host-python"
tar xf "$tarball" -C "$work" --strip-components=1

(
    cd "$work"
    ./configure --prefix="$prefix" --without-ensurepip > "$out/host-python/configure-$version.log" 2>&1
    make -j4 > "$out/host-python/make-$version.log" 2>&1
    make install > "$out/host-python/install-$version.log" 2>&1
)

rm -rf "$work"
printf '%s\n' "$prefix/bin"
