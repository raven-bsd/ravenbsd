#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K629: build the eleven shell/utility packages against the Raven sysroot
# built from this exact checkout, sequentially, and print one result line per
# package:
#
#   <package>	<status>	exit=<code>
#
# The exit status is 0 only when all eleven packages are `built`. A `libc-world`
# usage or missing-input error (exit 2) and a missing host tool (exit 77) stop
# the run: those are infrastructure failures, not package results. A package
# that fails to build is recorded and the batch continues.
#
# The gate uses the candidate `libc-world` harness and the K600 package inputs.
# The two package trees whose upstream build assumes Linux or BSD platform
# macros carry a K629-owned harness overlay: `harness-overlay/make` skips the
# documentation tree missing from the Debian dfsg source, and
# `harness-overlay/toybox` supplies the Raven platform branches and the public
# headers toybox omits. The overlay is a test input; it never edits a shared
# patch directory. `world.k629.toml` is the pinned 200-row manifest with the
# toybox applet exclusions that need a syscall Raven does not provide.
#
# The batch links dynamically against the integrated sysroot. The C++ package
# (snappy) needs the target C++ runtime in that sysroot, so the gate builds
# libcxxrt, libunwind and libcxx first and stages their `dest/usr` trees into
# the sysroot, exactly as the K600-200 wave does.
#
# Inputs (all read-only, owned by K600): the candidate harness, the filled
# `libc/ravenlibc/world.toml` manifest and the owner-supplied sources under
# `ravenbsd-packages/`. Override paths when needed:
#
#   K629_ARCH             target architecture (default x86_64)
#   K629_SYSROOT          sysroot directory (default build/<arch>/sysroot)
#   K629_PACKAGES         ravenbsd-packages directory (default: discovered upward)
#   K629_EVIDENCE         evidence directory (default: prjmgmt .../K629)
#   K629_RESULTS          libc-world results directory (default: <evidence>/results)
#   K629_DEPS_RESULTS     results directory for the declared dependencies
#   K629_OUT              private build tree (default: /media/bo/Rustworx/work/k629-build)
#   K629_LIBC_WORLD       prebuilt harness binary (default: candidate target/debug/libc-world)
#   K629_HARNESS_REV      harness revision recorded with K629_LIBC_WORLD
#   K629_WORLD            world manifest (default: this directory's world.k629.toml)
#   K629_CARGO            cargo command (default: cargo)

set -u

PACKAGES="zsh mksh toybox procps-ng psmisc diffutils gawk make xz-utils snappy pigz"
EXPECTED=11
# The C++ runtime rows are built before snappy so the target driver can link
# -lc++ -lcxxrt -lunwind from the sysroot. ncurses and zlib are the declared
# needs of the shell and compression rows.
DEPS="ncurses zlib libcxxrt libunwind libcxx"

# Keep the logical path: a minion clone is reached through the workspace symlink,
# and the read-only ravenbsd-packages/ravenbsd-prjmgmt siblings live beside that
# logical path, not beside the physical Rustworx path.
case $0 in
    /*) script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -L) ;;
    *) script_dir=$(CDPATH= cd -- "$PWD/$(dirname -- "$0")" && pwd -L) ;;
esac
root=$(CDPATH= cd -- "$script_dir/../../../.." && pwd -L)

find_up() {
    directory=$1
    name=$2
    while :; do
        if [ -d "$directory/$name" ]; then
            printf '%s\n' "$directory/$name"
            return 0
        fi
        if [ "$directory" = "/" ]; then
            return 1
        fi
        directory=$(dirname -- "$directory")
    done
}

ARCH=${K629_ARCH:-x86_64}
SYSROOT=${K629_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K629_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K629: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
EVIDENCE=${K629_EVIDENCE:-}
if [ -z "$EVIDENCE" ]; then
    prjmgmt=$(find_up "$root" ravenbsd-prjmgmt) || {
        echo "K629: ravenbsd-prjmgmt not found above $root" >&2
        exit 2
    }
    EVIDENCE=$prjmgmt/tickets/evidence/artifacts/K629
fi
RESULTS=${K629_RESULTS:-$EVIDENCE/results}
DEPS_RESULTS=${K629_DEPS_RESULTS:-$EVIDENCE/deps-results}
OUT=${K629_OUT:-/media/bo/Rustworx/work/k629-build}
CARGO=${K629_CARGO:-cargo}
WORLD=${K629_WORLD:-$script_dir/world.k629.toml}
if [ ! -f "$WORLD" ]; then
    echo "K629: missing world manifest $WORLD" >&2
    exit 2
fi
if [ ! -d "$root/tools/libc-world/patches" ]; then
    echo "K629: missing candidate harness patch directory $root/tools/libc-world/patches" >&2
    exit 2
fi
if [ ! -d "$script_dir/harness-overlay" ]; then
    echo "K629: missing K629 harness overlay $script_dir/harness-overlay" >&2
    exit 2
fi

# The pinned toolchain ships ld.lld under <sysroot>/lib/rustlib/<host>/bin/gcc-ld.
if ! command -v ld.lld >/dev/null 2>&1; then
    rust_sysroot=$(rustc --print sysroot 2>/dev/null) || rust_sysroot=
    rust_host=$(rustc -vV 2>/dev/null | sed -n 's/^host: //p')
    if [ -n "$rust_sysroot" ] && [ -n "$rust_host" ]; then
        candidate=$rust_sysroot/lib/rustlib/$rust_host/bin/gcc-ld
        if [ -x "$candidate/ld.lld" ]; then
            PATH=$candidate:$PATH
            export PATH
        fi
    fi
fi

mkdir -p "$OUT" "$RESULTS" "$DEPS_RESULTS" "$EVIDENCE/log" || exit 2
cd "$root" || exit 2

if [ -n "$(git status --porcelain)" ]; then
    echo "K629: working tree is not clean; the sysroot must come from the exact commit" >&2
    exit 2
fi

revision=$(git rev-parse HEAD) || exit 2
printf '%s\n' "$revision" >"$EVIDENCE/revision.txt"

HARNESS=${K629_LIBC_WORLD:-}
HARNESS_REV=${K629_HARNESS_REV:-}
if [ -n "$HARNESS" ]; then
    if [ ! -x "$HARNESS" ]; then
        echo "K629: K629_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    fi
    if [ -z "$HARNESS_REV" ]; then
        echo "K629: K629_HARNESS_REV is required with K629_LIBC_WORLD" >&2
        exit 2
    fi
else
    HARNESS=$root/target/debug/libc-world
    HARNESS_REV=$revision
    timeout 600 "$CARGO" build -q -p libc-world >"$EVIDENCE/log/libc-world-build.log" 2>&1
    rc=$?
    if [ "$rc" -ne 0 ]; then
        echo "K629: candidate libc-world build failed (exit $rc); see log/libc-world-build.log" >&2
        exit "$rc"
    fi
fi
if [ ! -x "$HARNESS" ]; then
    echo "K629: missing harness binary $HARNESS" >&2
    exit 2
fi

# The harness resolves its patch directory relative to the process working
# directory. Run it from an evidence-owned overlay that links every candidate
# patch directory and replaces only the two K629 package trees.
overlay_root=$EVIDENCE/harness-runtime
rm -rf "$overlay_root"
mkdir -p "$overlay_root/tools/libc-world/patches" || exit 2
for patch_dir in "$root"/tools/libc-world/patches/*; do
    [ -d "$patch_dir" ] || continue
    name=$(basename -- "$patch_dir")
    ln -s "$patch_dir" "$overlay_root/tools/libc-world/patches/$name" || exit 2
done
for patch_dir in "$script_dir"/harness-overlay/*; do
    [ -d "$patch_dir" ] || continue
    name=$(basename -- "$patch_dir")
    rm -f "$overlay_root/tools/libc-world/patches/$name"
    ln -s "$patch_dir" "$overlay_root/tools/libc-world/patches/$name" || exit 2
done

harness_sha=$(sha256sum "$HARNESS" | cut -d ' ' -f 1)
world_sha=$(sha256sum "$WORLD" | cut -d ' ' -f 1)
{
    printf 'path=%s\n' "$HARNESS"
    printf 'sha256=%s\n' "$harness_sha"
    printf 'revision=%s\n' "$HARNESS_REV"
    printf 'world=%s\n' "$WORLD"
    printf 'world_sha256=%s\n' "$world_sha"
    printf 'overlay=%s\n' "$overlay_root"
} >"$EVIDENCE/harness.txt"

echo "K629: sysroot from $revision ($ARCH), harness $HARNESS_REV"
timeout 600 "$CARGO" xtask libc-pack --arch "$ARCH" >"$EVIDENCE/log/libc-pack.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K629: libc-pack failed (exit $rc); see log/libc-pack.log" >&2
    exit "$rc"
fi
timeout 600 "$CARGO" xtask libc-link --arch "$ARCH" >"$EVIDENCE/log/libc-link.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K629: libc-link failed (exit $rc); see log/libc-link.log" >&2
    exit "$rc"
fi
if [ ! -d "$SYSROOT" ]; then
    echo "K629: missing sysroot $SYSROOT" >&2
    exit 2
fi
cat "$root/build/$ARCH/libc.stamp" "$root/build/$ARCH/libc-dso.stamp" \
    >"$EVIDENCE/sysroot-stamp.txt" 2>/dev/null || {
    echo "K629: missing libc stamps under build/$ARCH" >&2
    exit 2
}

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$EVIDENCE/manifest.tsv"
: >"$EVIDENCE/commands.log"
for package in $PACKAGES; do
    metadata=$PACKAGES_DIR/$package/package.toml
    if [ ! -f "$metadata" ]; then
        echo "K629: missing package metadata $metadata" >&2
        exit 2
    fi
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    if [ -z "$version" ] || [ -z "$url" ] || [ -z "$license" ] || [ -z "$sha256" ] || [ -z "$build" ]; then
        echo "K629: incomplete package metadata $metadata" >&2
        exit 2
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$EVIDENCE/manifest.tsv"
done

run_harness() {
    (cd "$overlay_root" && timeout 900 "$HARNESS" "$@")
}

build_package() {
    package=$1
    results_dir=$2
    log=$3
    command="$HARNESS build $package --arch $ARCH --jobs 1 --host-alias linux --timeout-secs 300 --link dynamic --keep --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $results_dir"
    printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
    run_harness build "$package" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs 300 --link dynamic --keep \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$results_dir" >"$log" 2>&1
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K629: libc-world infrastructure error for $package (exit $rc):" >&2
        tail -n 5 "$log" >&2
        exit "$rc"
    fi
    status=not-built
    result=$results_dir/$ARCH/$package.json
    if [ "$rc" -eq 0 ] && [ -f "$result" ]; then
        status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
        if [ -z "$status" ]; then
            status=no-status
        fi
    elif [ "$rc" -eq 124 ]; then
        status=timeout
    fi
    # A row without an install step reports zero staged bytes. Require the
    # real binary in the retained work tree so a harness status alone cannot
    # turn an unbuilt package into a green result.
    artifact=
    case $package in
        pigz) artifact=$OUT/$ARCH/pigz/src/pigz ;;
        toybox) artifact=$OUT/$ARCH/toybox/src/toybox ;;
    esac
    if [ "$status" = "built" ] && [ -n "$artifact" ] && [ ! -s "$artifact" ]; then
        status=missing-binary
    fi
    printf '%s\t%s\texit=%s\n' "$package" "$status" "$rc" | tee -a "$EVIDENCE/results.tsv"
    return 0
}

: >"$EVIDENCE/deps.tsv"
echo "K629: declared dependencies $DEPS"
for package in $DEPS; do
    build_package "$package" "$DEPS_RESULTS" "$EVIDENCE/log/build-dep-$package.log"
    line=$(tail -n 1 "$EVIDENCE/results.tsv")
    printf '%s\n' "$line" >>"$EVIDENCE/deps.tsv"
    status=$(printf '%s\n' "$line" | cut -f 2)
    if [ "$status" != "built" ]; then
        echo "K629: dependency $package did not build ($status); cannot build the package batch" >&2
        exit 1
    fi
done
# The dependency lines are not part of the eleven-package result table.
: >"$EVIDENCE/results.tsv"

for dep in libcxxrt libunwind libcxx; do
    source_tree=$OUT/$ARCH/$dep/dest/usr
    if [ ! -d "$source_tree" ]; then
        echo "K629: missing C++ runtime tree $source_tree" >&2
        exit 1
    fi
    cp -a "$source_tree/." "$SYSROOT/usr/" || exit 2
done
{
    printf 'libcxxrt=%s\n' "$(sha256sum "$SYSROOT/usr/lib/libcxxrt.a" 2>/dev/null | cut -d ' ' -f 1)"
    printf 'libcxx=%s\n' "$(sha256sum "$SYSROOT/usr/lib/libc++.a" 2>/dev/null | cut -d ' ' -f 1)"
    printf 'libunwind=%s\n' "$(sha256sum "$SYSROOT/usr/lib/libunwind.a" 2>/dev/null | cut -d ' ' -f 1)"
    printf 'cxx_headers=%s\n' "$(find "$SYSROOT/usr/include/c++/v1" -type f 2>/dev/null | wc -l)"
} >"$EVIDENCE/cxx-runtime.txt"

built=0
failed=0
for package in $PACKAGES; do
    build_package "$package" "$RESULTS" "$EVIDENCE/log/build-$package.log"
    line=$(tail -n 1 "$EVIDENCE/results.tsv")
    status=$(printf '%s\n' "$line" | cut -f 2)
    if [ "$status" = "built" ]; then
        built=$((built + 1))
    else
        failed=$((failed + 1))
    fi
done

printf 'K629: %d of %d shell/utility packages built, %d failed\n' \
    "$built" "$EXPECTED" "$failed"
if [ "$built" -eq "$EXPECTED" ] && [ "$failed" -eq 0 ]; then
    exit 0
fi
exit 1
