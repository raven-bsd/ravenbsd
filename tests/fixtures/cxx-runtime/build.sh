#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the K600-102 C++ runtime fixture and pack build/fixtures/cxx-runtime/initfs.img.
#
# The program is compiled with the target C++ driver (raven-c++) against the sysroot
# libc++/libcxxrt/libunwind runtime and runs as PID 1 in the base profile. The case
# executes it and requires its exact iostream lines and `init exited (0)`.
#
# Red-run controls (used to prove the case fails without the real runtime):
#   RAVEN_CXX_SKIP_STAGE=1  use the sysroot as found; do not build or stage the C++
#                           packages (remove an archive first to reproduce the failure).
#   RAVEN_CXXFLAGS=<flags>  extra compiler flags (for example -U of the rune-table define).

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
if [ "$arch" != x86_64 ]; then
    printf 'skipped: cxx-runtime is x86_64 only\n'
    exit 77
fi

out=${RAVEN_CXX_OUT:-$root/build/fixtures/cxx-runtime}
sysroot=$root/build/$arch/sysroot
packages=${RAVEN_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
driver=$out/out/$arch/bin/raven-c++
compile_log=$out/compile.log

mkdir -p "$out"

if [ ! -f "$sysroot/usr/lib/libc.a" ] || [ ! -f "$sysroot/usr/lib/crt1.o" ]; then
    cargo xtask libc-pack --arch "$arch"
fi

if [ "${RAVEN_CXX_SKIP_STAGE:-0}" != 1 ]; then
    need=0
    for file in \
        "$sysroot/usr/lib/libcxxrt.a" \
        "$sysroot/usr/lib/libc++.a" \
        "$sysroot/usr/lib/libunwind.a" \
        "$sysroot/usr/include/c++/v1/iostream" \
        "$out/out/$arch/bin/raven-cc" \
        "$driver"
    do
        [ -e "$file" ] || need=1
    done
    if [ "$need" = 1 ]; then
        if [ ! -d "$packages/libcxxrt" ]; then
            printf 'skipped: C++ package inputs not found under %s (set RAVEN_PACKAGES)\n' \
                "$packages" >&2
            exit 77
        fi
        for package in libcxxrt libunwind libcxx; do
            cargo run -q -p libc-world -- build "$package" \
                --host-alias linux --jobs 3 \
                --sysroot "$sysroot" \
                --packages "$packages" \
                --out "$out/out" \
                --results "$out/results"
        done
        stage=$out/out/$arch
        mkdir -p "$sysroot/usr/include" "$sysroot/usr/lib"
        cp -a "$stage/libcxx/dest/usr/include/c++" "$sysroot/usr/include/"
        cp -a "$stage/libcxx/dest/usr/lib/libc++.a" "$sysroot/usr/lib/"
        cp -a "$stage/libcxxrt/dest/usr/lib/libcxxrt.a" "$sysroot/usr/lib/"
        cp -a "$stage/libcxxrt/dest/usr/include/c++/v1/cxxabi.h" \
            "$sysroot/usr/include/c++/v1/"
        cp -a "$stage/libunwind/dest/usr/lib/libunwind.a" "$sysroot/usr/lib/"
    fi
fi

test -x "$driver" || {
    printf 'cxx-runtime: missing target C++ driver %s\n' "$driver" >&2
    exit 1
}

# shellcheck disable=SC2086 # RAVEN_CXXFLAGS is an intentional flag list.
"$driver" -v -static ${RAVEN_CXXFLAGS:-} \
    -o "$out/init" tests/fixtures/cxx-runtime/main.cc > "$compile_log" 2>&1 || {
    cat "$compile_log" >&2
    printf 'cxx-runtime: compile or link failed\n' >&2
    exit 1
}

if grep '/usr/include/c++' "$compile_log" | grep -v "$sysroot" | grep -q .; then
    printf 'cxx-runtime: host C++ include path found in the compile command\n' >&2
    exit 1
fi
if grep -qE '/usr/lib/(x86_64-linux-gnu/)?libstdc\+\+' "$compile_log"; then
    printf 'cxx-runtime: host C++ runtime found in the link command\n' >&2
    exit 1
fi
if ! readelf -l "$out/init" 2>/dev/null | grep -q GNU_EH_FRAME; then
    printf 'cxx-runtime: the executable has no PT_GNU_EH_FRAME unwind header\n' >&2
    exit 1
fi

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
    "$out/initfs.img" \
    /init="$out/init"

printf 'cxx-runtime: fixture built\n'
