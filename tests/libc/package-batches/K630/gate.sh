#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K630: build the security and archive package batch against one pinned Raven
# sysroot with the K600 libc-world harness and record every result.
#
# Exit 0 only when every named package reports `built`. Any missing input,
# harness failure, timeout or non-built status keeps the gate red.
#
# Inputs (read-only):
#   libc/ravenlibc/world.toml                      K600 manifest (row order, builders)
#   ../ravenbsd-packages/<package>/{package.toml,SHA256SUMS,<tarball>}
#   build/x86_64/sysroot                           pinned Raven sysroot
#
# Outputs:
#   $K630_WORK (default /media/bo/Rustworx/work/k630-build)  private build tree
#   $K630_RESULTS (default tickets/evidence/artifacts/K630/results)
#                                                  per-package JSON and revisions
set -eu

names="libarchive libressl mbedtls libsodium gmp libgpg-error-libgcrypt wget openssh dropbear openntpd opensmtpd"

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../.." && pwd)
workspace=${K630_WORKSPACE:-/home/bo/work/ravenos-workspace}
packages=${K630_PACKAGES:-$workspace/ravenbsd-packages}
sysroot=${K630_SYSROOT:-$root/build/x86_64/sysroot}
work=${K630_WORK:-/media/bo/Rustworx/work/k630-build}
results=${K630_RESULTS:-$workspace/ravenbsd-prjmgmt/tickets/evidence/artifacts/K630/results}

fail() {
    echo "K630: $*" >&2
    exit 2
}

[ -f "$root/libc/ravenlibc/world.toml" ] || fail "missing world manifest"
[ -d "$sysroot" ] || fail "missing sysroot $sysroot"
[ -d "$packages" ] || fail "missing package inputs $packages"

# Resolve ld.lld exactly as xtask's libc_pack_tools does: $LD_LLD, PATH, then
# the pinned Rust sysroot's gcc-ld copy. The harness and the generated wrapper
# both select lld by name, so expose the resolved linker on PATH.
lld=${LD_LLD:-}
if [ -z "$lld" ]; then
    lld=$(command -v ld.lld || true)
fi
if [ -z "$lld" ] && command -v rustc >/dev/null 2>&1; then
    rust_host=$(rustc -vV | sed -n 's/^host: //p')
    candidate=$(rustc --print sysroot)/lib/rustlib/$rust_host/bin/gcc-ld/ld.lld
    if [ -x "$candidate" ]; then
        lld=$candidate
    fi
fi
[ -n "$lld" ] || fail "ld.lld not found (set LD_LLD)"
[ -x "$lld" ] || fail "ld.lld is not executable: $lld"

mkdir -p "$work/logs" "$work/tarballs" "$work/bin" "$results/x86_64"
ln -sf "$lld" "$work/bin/ld.lld"
PATH=$work/bin:$PATH
export PATH

# The harness validates the canonical 200-row list, so give it a copy of that
# list with only this batch's frozen metadata filled in from the package inputs.
world=$work/world.toml
values=$work/values.txt
tarballs=$work/tarballs
: > "$values"
for name in $names; do
    meta=$packages/$name/package.toml
    sums=$packages/$name/SHA256SUMS
    [ -f "$meta" ] || fail "missing $meta"
    [ -f "$sums" ] || fail "missing $sums"
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$meta")
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$meta")
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$meta")
    tarball=$(awk 'NR == 1 { print $2 }' "$sums")
    [ -n "$version" ] || fail "missing version for $name"
    [ -n "$url" ] || fail "missing url for $name"
    [ -n "$sha256" ] || fail "missing sha256 for $name"
    [ -n "$tarball" ] || fail "missing tarball name for $name"
    [ -f "$packages/$name/$tarball" ] || fail "missing tarball $packages/$name/$tarball"
    printf '%s|%s|%s|%s|%s\n' "$name" "$version" "$url" "$sha256" "$tarball" >> "$values"
    ln -sf "$packages/$name/$tarball" "$tarballs/$tarball"
done

awk -F'|' '
    NR == FNR { version[$1] = $2; url[$1] = $3; sha256[$1] = $4; tarball[$1] = $5; next }
    /^\[\[package\]\]/ { name = "" }
    /^name = "/ {
        candidate = $0
        sub(/^name = "/, "", candidate)
        sub(/"$/, "", candidate)
        if (candidate in version) name = candidate
    }
    name != "" && /^version = / { printf "version = \"%s\"\n", version[name]; next }
    name != "" && /^url = / { printf "url = \"%s\"\n", url[name]; next }
    name != "" && /^sha256 = / { printf "sha256 = \"%s\"\n", sha256[name]; next }
    name != "" && /^tarball = / { printf "tarball = \"%s\"\n", tarball[name]; next }
    { print }
' "$values" "$root/libc/ravenlibc/world.toml" > "$world"

revision=$(git -C "$root" rev-parse HEAD)
stamp=$root/build/x86_64/libc.stamp
sysroot_stamp=absent
[ -f "$stamp" ] && sysroot_stamp=$(sha256sum "$stamp" | cut -d' ' -f1)
{
    echo "revision=$revision"
    echo "sysroot=$sysroot"
    echo "sysroot_stamp_sha256=$sysroot_stamp"
    echo "packages=$packages"
    echo "ld_lld=$lld"
    echo "clang=$(clang --version | head -n 1)"
    echo "host=$(uname -m)"
    echo "nproc=$(nproc)"
} > "$results/revision.txt"

git -C "$root" status --porcelain > "$results/git-status.txt"

built=0
total=0
: > "$results/status.tsv"
for name in $names; do
    total=$((total + 1))
    log=$work/logs/$name.log
    code=0
    # Three pipeline steps (configure, make, install), each capped at 300 s by
    # --timeout-secs, plus one minute of harness overhead.
    ( cd "$root" && timeout 960 cargo run -q -p libc-world -- build "$name" \
        --arch x86_64 --sysroot "$sysroot" --tarballs "$tarballs" \
        --world "$world" --out "$work" --results "$results" \
        --jobs 1 --timeout-secs 300 --host-alias linux --link static ) > "$log" 2>&1 \
        || code=$?
    json=$results/x86_64/$name.json
    status=no-result
    if [ -f "$json" ]; then
        status=$(sed -n 's/.*"status": *"\([^"]*\)".*/\1/p' "$json" | head -n 1)
        [ -n "$status" ] || status=unparsed-result
    fi
    if [ "$code" -ne 0 ]; then
        status="$status(command-exit=$code)"
    fi
    if [ "$status" = built ]; then
        built=$((built + 1))
    fi
    printf '%s\t%s\n' "$name" "$status" >> "$results/status.tsv"
    printf 'K630 %s: %s\n' "$name" "$status"
done

echo "K630: $built of $total packages built"
[ "$built" -eq "$total" ]
