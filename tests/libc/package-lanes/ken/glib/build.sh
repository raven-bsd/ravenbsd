#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-181 glib lane: build exactly one named package, glib, from the frozen
# package input against the Raven sysroot of this checkout. No --all, no
# subset and no second package name are accepted by this lane.
#
#   sh tests/libc/package-lanes/ken/glib/build.sh
#
# glib is Meson-only, so the lane requires meson >= 1.4.0 on PATH (override
# with K600_181_MESON). Its pcre2, libffi and zlib inputs are prebuilt package
# trees staged under K600_181_DEPS; this lane never builds another package.

set -eu

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)

arch=${K600_181_ARCH:-x86_64}
sysroot=${K600_181_SYSROOT:-$root/build/$arch/sysroot}
world=${K600_181_WORLD:-$root/libc/ravenlibc/world.toml}
packages=${K600_181_PACKAGES:-/home/bo/work/ravenos-workspace/ravenbsd-packages}
deps=${K600_181_DEPS:-/media/bo/Rustworx/work/k600-build}
out=${K600_181_OUT:-/tmp/opencode/k600-181/out}
results=${K600_181_RESULTS:-/tmp/opencode/k600-181/results}
cargo=${K600_181_CARGO:-cargo}
pack_timeout=${K600_181_PACK_TIMEOUT:-300}
build_timeout=${K600_181_TIMEOUT_SECS:-900}
meson_bin=${K600_181_MESON:-}
if [ -z "$meson_bin" ]; then
    if [ -x "$deps/host-meson-venv/bin/meson" ]; then
        meson_bin=$deps/host-meson-venv/bin/meson
    else
        meson_bin=meson
    fi
fi

test -f "$world" || {
    echo "K600-181: missing world manifest $world" >&2
    exit 2
}
test -f "$packages/glib/package.toml" || {
    echo "K600-181: missing glib package input under $packages" >&2
    exit 2
}
meson_bin=$(command -v "$meson_bin") || {
    echo "K600-181: meson is not on PATH (need >= 1.4.0)" >&2
    exit 2
}
meson_version=$("$meson_bin" --version)
meson_major=${meson_version%%.*}
meson_rest=${meson_version#*.}
meson_minor=${meson_rest%%.*}
if [ "$meson_major" -lt 1 ] || { [ "$meson_major" -eq 1 ] && [ "$meson_minor" -lt 4 ]; }; then
    echo "K600-181: meson $meson_version is too old (need >= 1.4.0)" >&2
    exit 2
fi
case ":$PATH:" in
    *":$(dirname -- "$meson_bin"):"*) ;;
    *) PATH=$(dirname -- "$meson_bin"):$PATH ;;
esac
export PATH

cd "$root" || exit 2
timeout "$pack_timeout" "$cargo" xtask libc-pack --arch "$arch" || {
    rc=$?
    echo "K600-181: libc-pack failed (exit $rc)" >&2
    exit "$rc"
}
timeout "$pack_timeout" "$cargo" xtask libc-link --arch "$arch" || {
    rc=$?
    echo "K600-181: libc-link failed (exit $rc)" >&2
    exit "$rc"
}
test -d "$sysroot" || {
    echo "K600-181: missing sysroot $sysroot" >&2
    exit 2
}

for need in pcre2 libffi zlib; do
    if [ ! -d "$out/$arch/$need/dest" ]; then
        test -d "$deps/$arch/$need/dest" || {
            echo "K600-181: missing prebuilt dependency $deps/$arch/$need/dest" >&2
            exit 2
        }
        mkdir -p "$out/$arch/$need"
        cp -R "$deps/$arch/$need/dest" "$out/$arch/$need/dest"
    fi
done

mkdir -p "$out" "$results"
log=$out/glib-build.log
timeout "$build_timeout" "$cargo" run -q -p libc-world -- build glib \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs "$build_timeout" \
    --world "$world" --sysroot "$sysroot" --packages "$packages" \
    --out "$out" --results "$results" --keep >"$log" 2>&1
rc=$?
if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
    echo "K600-181: libc-world infrastructure error for glib (exit $rc):" >&2
    tail -n 10 "$log" >&2
    exit "$rc"
fi

result=$results/$arch/glib.json
status=not-built
if [ -f "$result" ]; then
    status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
    [ -n "$status" ] || status=no-status
fi
if [ "$status" = "built" ]; then
    echo "K600-181: glib built"
    exit 0
fi
echo "K600-181: glib $status (harness exit $rc)" >&2
tail -n 20 "$log" >&2
exit 1
