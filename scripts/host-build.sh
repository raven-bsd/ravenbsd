#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the Linux KPI driver host as a separate add-on package. The build runs
# the existing P4-KPI host build in a clean worktree of REV, stages the host
# binary, the unmodified GPL-2.0 driver source, the GPL and BSD licences and a
# manifest that binds every input path, revision and SHA-256. The add-on is a
# separate process and is never linked into the BSD-3-Clause base.
#
# Usage:
#   sh scripts/host-build.sh --out DIR [--rev REV]

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/.." && pwd)
. "$root/scripts/lib.sh"

driver_path=drivers/net/ethernet/intel/e1000
package=linux-kpi-host
schema=ravenbsd-host-build/1

usage() {
    cat <<'EOF'
usage: scripts/host-build.sh --out DIR [--rev REV]

Build the Linux KPI host add-on in a clean worktree of REV (default HEAD) and
write the staged package and manifest.json under DIR. DIR is recreated. The
read-only Linux donor must exist under ravenbsd-resources.
EOF
}

sha256_file() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        shasum -a 256 "$1" | awk '{print $1}'
    fi
}

sha256_stream() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum | awk '{print $1}'
    else
        shasum -a 256 | awk '{print $1}'
    fi
}

file_mode() {
    if stat -c '%a' "$1" >/dev/null 2>&1; then
        stat -c '%a' "$1"
    else
        stat -f '%Lp' "$1"
    fi
}

out=
rev=HEAD
while [ $# -gt 0 ]; do
    case "$1" in
        --out)
            [ $# -ge 2 ] || die "host-build: --out needs a value"
            out=$2
            shift 2
            ;;
        --rev)
            [ $# -ge 2 ] || die "host-build: --rev needs a value"
            rev=$2
            shift 2
            ;;
        -h | --help)
            usage
            exit 0
            ;;
        *)
            usage >&2
            die "host-build: unknown argument $1"
            ;;
    esac
done
if [ -z "$out" ]; then
    usage >&2
    die "host-build: --out is required"
fi
case "$out" in
    /*) ;;
    *) out=$(pwd)/$out ;;
esac
case "$out" in
    / | "$HOME" | "$root")
        die "host-build: refusing to replace $out"
        ;;
esac
case "$root/" in
    "$out"/*)
        die "host-build: --out must not contain the repository"
        ;;
esac

rev_sha=$(git -C "$root" rev-parse --verify "$rev^{commit}") ||
    die "host-build: unknown revision $rev"

donor=
for candidate in \
    "$root/../../ravenbsd-resources/linux" \
    "$root/../ravenbsd-resources/linux" \
    "$root/../../../ravenbsd-resources/linux"; do
    if [ -d "$candidate/$driver_path" ]; then
        donor=$(CDPATH= cd -P -- "$candidate" && pwd)
        break
    fi
done
[ -n "$donor" ] || die "host-build: ravenbsd-resources/linux not found"
donors_lock=$(dirname "$donor")/donors.lock
driver_rev=$(awk '$1 == "linux" { print $2; exit }' "$donors_lock")
[ -n "$driver_rev" ] || die "host-build: no linux revision in $donors_lock"
donor_head=$(git -C "$donor" rev-parse HEAD)
[ "$donor_head" = "$driver_rev" ] ||
    die "host-build: donor HEAD $donor_head is not donors.lock $driver_rev"

mkdir -p "$(dirname "$out")"
rm -rf "$out"
mkdir -p "$out"
stage=$out/stage
manifest=$out/manifest.json
inputs_tmp=$out/.inputs.jsonl
files_tmp=$out/.files.jsonl

# The unchanged P4-KPI build locates ravenbsd-resources relative to its own
# tree; keep the clean worktree at the sibling depth where the workspace donor
# checkout is visible.
work=$(dirname "$root")/host-build-worktree
cleanup() {
    git -C "$root" worktree remove --force "$work" >/dev/null 2>&1 || true
    rm -rf "$work"
    git -C "$root" worktree prune >/dev/null 2>&1 || true
}
trap cleanup EXIT HUP INT TERM
git -C "$root" worktree remove --force "$work" >/dev/null 2>&1 || true
rm -rf "$work"
git -C "$root" worktree add --detach "$work" "$rev_sha" >/dev/null
log "host-build: clean worktree at $rev_sha"

SOURCE_DATE_EPOCH=$(git -C "$root" log -1 --format=%ct "$rev_sha")
export SOURCE_DATE_EPOCH
export TZ=UTC

log "host-build: building the Linux KPI host"
sh "$work/addons/drivers/linux-kpi/build.sh"
host_bin=$work/build/linux-kpi/linux-kpi
driver_src=$work/build/linux-kpi/src/e1000
[ -x "$host_bin" ] || die "host-build: the host build produced no $host_bin"

mkdir -p "$stage/bin" "$stage/licenses" "$stage/share/linux-kpi/e1000"
cp "$host_bin" "$stage/bin/linux-kpi"
cp "$root/addons/drivers/host-build/linux-kpi-host" "$stage/bin/linux-kpi-host"
cp "$root/addons/drivers/host-build/NOTICE" "$stage/NOTICE"
cp "$root/LICENSE" "$stage/licenses/BSD-3-Clause.txt"
git -C "$donor" cat-file -p "HEAD:LICENSES/preferred/GPL-2.0" >"$stage/licenses/GPL-2.0"
cp "$driver_src"/* "$stage/share/linux-kpi/e1000/"
chmod 644 "$stage/NOTICE" "$stage/licenses/"* "$stage/share/linux-kpi/e1000/"*
chmod 755 "$stage/bin/"*

: >"$inputs_tmp"
emit_input() {
    kind=$1
    path=$2
    digest=$3
    revision=$4
    printf '{"kind": "%s", "path": "%s", "sha256": "%s", "revision": "%s"}\n' \
        "$kind" "$path" "$digest" "$revision" >>"$inputs_tmp"
}
for path in \
    scripts/host-build.sh \
    LICENSE \
    addons/drivers/host-build/linux-kpi-host \
    addons/drivers/host-build/NOTICE \
    addons/drivers/linux-kpi/build.sh \
    addons/drivers/linux-kpi/include/linux/kpi_all.h \
    addons/drivers/linux-kpi/src/kpi.c \
    addons/drivers/linux-kpi/src/main.c; do
    emit_input host "$path" "$(sha256_file "$work/$path")" "$rev_sha"
done
for path in \
    "$driver_path/e1000_main.c" \
    "$driver_path/e1000_hw.c" \
    "$driver_path/e1000_hw.h" \
    "$driver_path/e1000_ethtool.c" \
    "$driver_path/e1000_param.c" \
    "$driver_path/e1000.h" \
    "$driver_path/e1000_osdep.h" \
    "$driver_path/Makefile"; do
    digest=$(git -C "$donor" cat-file blob "HEAD:$path" | sha256_stream)
    emit_input driver "$path" "$digest" "$driver_rev"
done
emit_input licence "LICENSES/preferred/GPL-2.0" \
    "$(git -C "$donor" cat-file blob HEAD:LICENSES/preferred/GPL-2.0 | sha256_stream)" \
    "$driver_rev"

: >"$files_tmp"
find "$stage" -type f | LC_ALL=C sort | while IFS= read -r file; do
    relative=${file#"$stage/"}
    printf '{"path": "%s", "sha256": "%s", "mode": "%s"}\n' \
        "$relative" "$(sha256_file "$file")" "$(file_mode "$file")" >>"$files_tmp"
done

{
    printf '{\n'
    printf '  "schema": "%s",\n' "$schema"
    printf '  "package": "%s",\n' "$package"
    printf '  "host_revision": "%s",\n' "$rev_sha"
    printf '  "driver": {"name": "linux", "revision": "%s", "path": "%s"},\n' \
        "$driver_rev" "$driver_path"
    printf '  "inputs": [\n'
    sed 's/^/    /; $!s/$/,/' "$inputs_tmp"
    printf '  ],\n'
    printf '  "files": [\n'
    sed 's/^/    /; $!s/$/,/' "$files_tmp"
    printf '  ]\n'
    printf '}\n'
} >"$manifest"
rm -f "$inputs_tmp" "$files_tmp"

log "host-build: manifest $manifest $(sha256_file "$manifest")"
log "host-build: staged $stage"
