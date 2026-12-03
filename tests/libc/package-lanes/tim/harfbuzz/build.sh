#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-184 harfbuzz lane: build exactly one named package, harfbuzz, from the
# frozen package input against the Raven sysroot of this exact checkout. No
# --all, no subset and no second package name are accepted by this lane.
#
#   sh tests/libc/package-lanes/tim/harfbuzz/build.sh
#
# harfbuzz is C++, so the sysroot must carry the libc++ headers and the shared
# libc++/libcxxrt/libunwind runtime. They are staged here from a package-world
# output tree that already built those three packages; this lane never builds
# another package. Set K600_184_SKIP_PACK=1 to use the current sysroot without
# repacking it. Paths can be overridden with the K600_184_* variables below.

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

arch=${K600_184_ARCH:-x86_64}
sysroot=${K600_184_SYSROOT:-$root/build/$arch/sysroot}
world=${K600_184_WORLD:-$root/libc/ravenlibc/world.toml}
packages=${K600_184_PACKAGES:-}
if [ -z "$packages" ]; then
    directory=$root
    while :; do
        if [ -d "$directory/ravenbsd-packages" ]; then
            packages=$directory/ravenbsd-packages
            break
        fi
        if [ "$directory" = "/" ]; then
            echo "K600-184: ravenbsd-packages not found above $root" >&2
            exit 2
        fi
        directory=$(dirname -- "$directory")
    done
fi
cxx_stage=${K600_184_CXX_STAGE:-/media/bo/Rustworx/work/k600-build}
out=${K600_184_OUT:-/tmp/opencode/k600-184/out}
results=${K600_184_RESULTS:-/tmp/opencode/k600-184/results}
cargo=${K600_184_CARGO:-cargo}
pack_timeout=${K600_184_PACK_TIMEOUT:-600}
build_timeout=${K600_184_TIMEOUT_SECS:-900}

test -f "$packages/harfbuzz/package.toml" || {
    echo "K600-184: missing harfbuzz package input under $packages" >&2
    exit 2
}
test -f "$world" || {
    echo "K600-184: missing world manifest $world" >&2
    exit 2
}

cd "$root" || exit 2
if [ "${K600_184_SKIP_PACK:-0}" != "1" ]; then
    timeout "$pack_timeout" "$cargo" xtask libc-pack --arch "$arch" || {
        rc=$?
        echo "K600-184: libc-pack failed (exit $rc)" >&2
        exit "$rc"
    }
    timeout "$pack_timeout" "$cargo" xtask libc-link --arch "$arch" || {
        rc=$?
        echo "K600-184: libc-link failed (exit $rc)" >&2
        exit "$rc"
    }
fi

# The C++ runtime is a lane input until the sysroot packer carries it; the
# three packages are already built in the stage tree, never rebuilt here.
for package in libcxx libcxxrt libunwind; do
    test -d "$cxx_stage/$arch/$package/dest/usr" || {
        echo "K600-184: missing C++ runtime input $cxx_stage/$arch/$package/dest/usr" >&2
        exit 2
    }
done
cp -a "$cxx_stage/$arch/libcxx/dest/usr/include/c++" "$sysroot/usr/include/"
cp -a "$cxx_stage/$arch/libcxx/dest/usr/lib/"libc++.so* "$sysroot/usr/lib/"
cp -a "$cxx_stage/$arch/libcxxrt/dest/usr/lib/"libcxxrt.so* "$sysroot/usr/lib/"
cp -a "$cxx_stage/$arch/libunwind/dest/usr/lib/"libunwind.so* "$sysroot/usr/lib/"
cp -a "$cxx_stage/$arch/libcxxrt/dest/usr/include/c++/v1/cxxabi.h" \
    "$sysroot/usr/include/c++/v1/"

for header in c++/v1/iostream c++/v1/cxxabi.h; do
    test -f "$sysroot/usr/include/$header" || {
        echo "K600-184: missing sysroot header $header" >&2
        exit 1
    }
done
for library in libc++.so.1 libcxxrt.so.1 libunwind.so.1; do
    test -f "$sysroot/usr/lib/$library" || {
        echo "K600-184: missing sysroot library $library" >&2
        exit 1
    }
done

mkdir -p "$out" "$results"
log=$out/harfbuzz-build.log
timeout "$build_timeout" "$cargo" run -q -p libc-world -- build harfbuzz \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs "$build_timeout" \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-184: libc-world infrastructure error for harfbuzz (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$results/$arch/harfbuzz.json
status=not-built
if [ -f "$result" ]; then
    status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
    [ -n "$status" ] || status=no-status
fi
if [ "$status" = "built" ]; then
    echo "K600-184: harfbuzz built"
    exit 0
fi
echo "K600-184: harfbuzz $status (harness exit $rc)" >&2
tail -n 20 "$log" >&2
exit 1
