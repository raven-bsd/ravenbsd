#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-171 abuild lane: build exactly one named package, abuild, from the
# frozen package input against the Raven sysroot of this exact checkout. No
# --all, no subset and no second package name are accepted by this lane.
#
#   sh tests/libc/package-lanes/dave/abuild/build.sh
#
# abuild's helpers link against OpenSSL and zlib. The world row does not yet
# declare them as staged dependencies, so this lane stages the headers, the
# shared runtime and the pkg-config metadata from an existing package-world
# output tree; it never builds another package. Set K600_171_SKIP_PACK=1 to
# use the current sysroot without repacking it. Paths can be overridden with
# the K600_171_* variables below.

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

arch=${K600_171_ARCH:-x86_64}
sysroot=${K600_171_SYSROOT:-$root/build/$arch/sysroot}
world=${K600_171_WORLD:-$root/libc/ravenlibc/world.toml}
packages=${K600_171_PACKAGES:-}
if [ -z "$packages" ]; then
    directory=$root
    while :; do
        if [ -d "$directory/ravenbsd-packages" ]; then
            packages=$directory/ravenbsd-packages
            break
        fi
        if [ "$directory" = "/" ]; then
            echo "K600-171: ravenbsd-packages not found above $root" >&2
            exit 2
        fi
        directory=$(dirname -- "$directory")
    done
fi
stage=${K600_171_STAGE:-/media/bo/Rustworx/work/k600-build}
out=${K600_171_OUT:-/tmp/opencode/k600-171/out}
results=${K600_171_RESULTS:-/tmp/opencode/k600-171/results}
cargo=${K600_171_CARGO:-cargo}
pack_timeout=${K600_171_PACK_TIMEOUT:-900}
build_timeout=${K600_171_TIMEOUT_SECS:-900}

test -f "$packages/abuild/package.toml" || {
    echo "K600-171: missing abuild package input under $packages" >&2
    exit 2
}
test -f "$world" || {
    echo "K600-171: missing world manifest $world" >&2
    exit 2
}

cd "$root" || exit 2
if [ "${K600_171_SKIP_PACK:-0}" != "1" ]; then
    timeout "$pack_timeout" "$cargo" xtask libc-pack --arch "$arch" || {
        rc=$?
        echo "K600-171: libc-pack failed (exit $rc)" >&2
        exit "$rc"
    }
fi

# The OpenSSL and zlib runtime is a lane input until the world row declares
# them; both packages are already built in the stage tree, never rebuilt here.
for package in openssl zlib; do
    test -d "$stage/$arch/$package/dest/usr" || {
        echo "K600-171: missing package input $stage/$arch/$package/dest/usr" >&2
        exit 2
    }
done
cp -a "$stage/$arch/zlib/dest/usr/include/zlib.h" \
    "$stage/$arch/zlib/dest/usr/include/zconf.h" "$sysroot/usr/include/"
cp -a "$stage/$arch/zlib/dest/usr/lib/"libz.* "$sysroot/usr/lib/"
cp -a "$stage/$arch/openssl/dest/usr/include/openssl" "$sysroot/usr/include/"
cp -a "$stage/$arch/openssl/dest/usr/lib/"libssl.* "$sysroot/usr/lib/"
cp -a "$stage/$arch/openssl/dest/usr/lib/"libcrypto.* "$sysroot/usr/lib/"
mkdir -p "$sysroot/usr/lib/pkgconfig"
cp -a "$stage/$arch/zlib/dest/usr/lib/pkgconfig/zlib.pc" "$sysroot/usr/lib/pkgconfig/"
cp -a "$stage/$arch/openssl/dest/usr/lib/pkgconfig/"*.pc "$sysroot/usr/lib/pkgconfig/"

for header in openssl/evp.h zlib.h; do
    test -f "$sysroot/usr/include/$header" || {
        echo "K600-171: missing sysroot header $header" >&2
        exit 1
    }
done
for library in libssl.so.3 libcrypto.so.3 libz.so.1; do
    test -f "$sysroot/usr/lib/$library" || {
        echo "K600-171: missing sysroot library $library" >&2
        exit 1
    }
done

mkdir -p "$out" "$results"
log=$out/abuild-build.log
timeout "$build_timeout" "$cargo" run -q -p libc-world -- build abuild \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs "$build_timeout" \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-171: libc-world infrastructure error for abuild (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$results/$arch/abuild.json
status=not-built
if [ -f "$result" ]; then
    status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
    [ -n "$status" ] || status=no-status
fi
if [ "$status" = "built" ]; then
    echo "K600-171: abuild built"
    exit 0
fi
echo "K600-171: abuild $status (harness exit $rc)" >&2
exit 1
