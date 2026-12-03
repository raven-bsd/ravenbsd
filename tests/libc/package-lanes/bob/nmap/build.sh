#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-163 nmap lane: build exactly one named package, nmap, against the Raven
# sysroot. The lane manifest carries the nmap row (pcap, lua, pcre2, zlib and
# the bundled liblinear overlay) because the shared world row is owned by the
# K600-122 row integration.
#
#   sh tests/libc/package-lanes/bob/nmap/build.sh
#
# Prebuilt dependency prefixes are inputs; this script never builds another
# package. Set NMAP_SKIP_PACK=1 to use the current sysroot without repacking.

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

arch=${NMAP_ARCH:-x86_64}
sysroot=${NMAP_SYSROOT:-$root/build/$arch/sysroot}
world=${NMAP_WORLD:-$script_dir/world.nmap.toml}
packages=${NMAP_PACKAGES:-}
if [ -z "$packages" ]; then
    directory=$root
    while :; do
        if [ -d "$directory/ravenbsd-packages" ]; then
            packages=$directory/ravenbsd-packages
            break
        fi
        if [ "$directory" = "/" ]; then
            echo "K600-163: ravenbsd-packages not found above $root" >&2
            exit 2
        fi
        directory=$(dirname -- "$directory")
    done
fi
out=${NMAP_OUT:-/tmp/opencode/k600-163/out}
results=${NMAP_RESULTS:-/tmp/opencode/k600-163/results}
deps=${NMAP_DEPS_DIR:-/media/bo/Rustworx/work/k600-build}
cxx=${NMAP_CXX_STAGE:-/media/bo/Rustworx/work/k600-build-steve}
build_timeout=${NMAP_BUILD_TIMEOUT:-900}

test -f "$packages/nmap/package.toml" || {
    echo "K600-163: missing nmap package input under $packages" >&2
    exit 2
}
test -f "$world" || {
    echo "K600-163: missing lane manifest $world" >&2
    exit 2
}

cd "$root" || exit 2
if [ "${NMAP_SKIP_PACK:-0}" != "1" ]; then
    timeout "$build_timeout" cargo xtask libc-pack --arch "$arch" || {
        rc=$?
        echo "K600-163: libc-pack failed (exit $rc)" >&2
        exit "$rc"
    }
fi

# The target C++ runtime is a lane input until the sysroot packer carries it.
for item in libcxx libcxxrt libunwind; do
    test -d "$cxx/$arch/$item/dest/usr" || {
        echo "K600-163: missing C++ runtime input $cxx/$arch/$item/dest/usr" >&2
        exit 2
    }
done
mkdir -p "$sysroot/usr/include" "$sysroot/usr/lib"
cp -a "$cxx/$arch/libcxx/dest/usr/include/c++" "$sysroot/usr/include/"
cp -a "$cxx/$arch/libcxx/dest/usr/lib/libc++.a" "$sysroot/usr/lib/"
cp -a "$cxx/$arch/libcxxrt/dest/usr/lib/libcxxrt.a" "$sysroot/usr/lib/"
cp -a "$cxx/$arch/libcxxrt/dest/usr/include/c++/v1/cxxabi.h" "$sysroot/usr/include/c++/v1/"
cp -a "$cxx/$arch/libunwind/dest/usr/lib/libunwind.a" "$sysroot/usr/lib/"

for need in libpcap lua pcre2 zlib; do
    if [ ! -d "$out/$arch/$need/dest" ]; then
        test -d "$deps/$arch/$need/dest" || {
            echo "K600-163: missing prebuilt dependency $deps/$arch/$need/dest" >&2
            exit 2
        }
        mkdir -p "$out/$arch/$need"
        cp -R "$deps/$arch/$need/dest" "$out/$arch/$need/dest"
    fi
done

mkdir -p "$out" "$results"
log=$out/nmap-build.log
timeout "$build_timeout" cargo run -q -p libc-world -- build nmap \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs "$build_timeout" \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-163: libc-world infrastructure error for nmap (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$results/$arch/nmap.json
status=not-built
if [ -f "$result" ]; then
    status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
    [ -n "$status" ] || status=no-status
fi
if [ "$status" = "built" ]; then
    echo "K600-163: nmap built"
    exit 0
fi
echo "K600-163: nmap $status (harness exit $rc)" >&2
exit 1
