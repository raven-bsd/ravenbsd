#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build exactly one named K600 package against this checkout's x86-64 sysroot.
#
# Usage: sh tests/libc/package-lanes/steve/build.sh <package>
#
# The result JSON is written under K600_LANE_RESULTS and the build tree under
# K600_LANE_OUT. Both default to the owner-selected Rustworx and prjmgmt
# locations; override them in a different environment.

set -eu

if [ "$#" -ne 1 ]; then
    echo "usage: $0 <package>" >&2
    exit 2
fi

package=$1
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
packages=${K600_LANE_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
out=${K600_LANE_OUT:-/media/bo/Rustworx/work/k600-build}
results=${K600_LANE_RESULTS:-/home/bo/work/ravenos-workspace/ravenbsd-prjmgmt/tickets/evidence/artifacts/K600-55/results}
arch=${K600_LANE_ARCH:-x86_64}

cd "$root"

# rustc 1.85 requires LLVM 19.1.7 as a host tool, and the Debian dfsg tarball
# strips src/llvm-project: build the pinned LLVM 19 and point rustc at it.
if [ "$package" = rustc-cargo ] || [ "$package" = llvm ]; then
    llvm_bin=$(sh tests/libc/package-lanes/steve/build-llvm.sh)
    LLVM_CONFIG=$llvm_bin/llvm-config
    LLVM_NATIVE_TOOL_DIR=$llvm_bin
    export LLVM_CONFIG LLVM_NATIVE_TOOL_DIR
fi

# GCC's target libraries are compiled by CC_FOR_TARGET; the package's own xgcc
# is linked against the Raven sysroot and cannot run on the build machine, so a
# host-native GCC 14 build compiler compiles them.
if [ "$package" = gcc ]; then
    gcc_build=$(sh tests/libc/package-lanes/steve/build-gcc-build-compiler.sh)
    CC_FOR_TARGET=$gcc_build/raven-gcc-build-cc
    CXX_FOR_TARGET=$gcc_build/raven-gcc-build-c++
    GCC_FOR_TARGET=$CC_FOR_TARGET
    GFORTRAN_FOR_TARGET=$gcc_build/raven-gcc-build-gfortran
    F77_FOR_TARGET=$GFORTRAN_FOR_TARGET
    FC_FOR_TARGET=$GFORTRAN_FOR_TARGET
    OBJC_FOR_TARGET=$gcc_build/raven-gcc-build-objc
    export CC_FOR_TARGET CXX_FOR_TARGET GCC_FOR_TARGET GFORTRAN_FOR_TARGET F77_FOR_TARGET FC_FOR_TARGET OBJC_FOR_TARGET
fi

# CPython 3.13 refuses a build interpreter whose version differs from its own,
# and the host python is 3.10: build a native 3.13.5 from the same pinned source
# and put it on PATH for the target configure.
if [ "$package" = python3 ]; then
    python_bin=$(sh tests/libc/package-lanes/steve/build-python.sh)
    PATH=$python_bin:$PATH
    export PATH
fi

cargo xtask libc-pack --arch "$arch" >/dev/null
cargo xtask libc-link --arch "$arch" >/dev/null
cargo run -q -p libc-world -- build "$package" \
    --host-alias linux --jobs 3 \
    --sysroot "build/$arch/sysroot" \
    --packages "$packages" \
    --out "$out" \
    --results "$results" \
    --keep

status=$(python3 - "$results/$arch/$package.json" <<'PY'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as handle:
    print(json.load(handle)["status"])
PY
)
echo "$package: $status"
test "$status" = built
