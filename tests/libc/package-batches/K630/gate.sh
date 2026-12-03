#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K630: build the eleven security and archive packages against the Raven
# sysroot built from this exact checkout, sequentially, and print one result
# line per package:
#
#   <package>	<status>	exit=<code>
#
# The exit status is 0 only when all eleven packages are `built`. A
# `libc-world` usage or missing-input error (exit 2) and a missing host tool
# (exit 77) stop the run: those are infrastructure failures, not package
# results. A package that fails to build is recorded and the batch continues.
#
# The batch links dynamically against the integrated sysroot. The dynamic
# wrapper compiles with -fPIC and the CMake toolchain links try-compiles as
# executables, so configure checks such as check_function_exists see the real
# target symbol surface instead of reporting every probe present.
#
# Inputs (all read-only, owned by K600): `libc-world` with `--packages`, the
# filled `libc/ravenlibc/world.toml` manifest and the owner-supplied sources
# under `ravenbsd-packages/`. Override paths when needed:
#
#   K630_ARCH        target architecture (default x86_64)
#   K630_SYSROOT     sysroot directory (default build/<arch>/sysroot)
#   K630_PACKAGES    ravenbsd-packages directory (default: discovered upward)
#   K630_EVIDENCE    evidence directory (default: prjmgmt tickets/evidence/artifacts/K630)
#   K630_RESULTS     libc-world results directory (default: <evidence>/results)
#   K630_DEPS_RESULTS results directory for the declared dependencies
#   K630_OUT         private build tree (default: /media/bo/Rustworx/work/k630-build)
#   K630_LIBC_WORLD  prebuilt libc-world binary to use instead of `cargo run`;
#                    pre-integration harness input, paired with K630_HARNESS_REV
#   K630_HARNESS_REV the harness revision recorded when K630_LIBC_WORLD is set
#   K630_WORLD       world manifest for the harness (default: this checkout's
#                    libc/ravenlibc/world.toml)

set -u

PACKAGES="libarchive libressl mbedtls libsodium gmp libgpg-error-libgcrypt wget openssh dropbear openntpd opensmtpd"
EXPECTED=11
# Declared `needs` of the eleven batch rows: zlib and openssl for libarchive,
# wget and openssh; bzip2, xz-utils, lz4 and zstd for libarchive; libgpg-error
# for libgpg-error-libgcrypt, libevent for opensmtpd and libpsl for wget. They
# are built first so the needs graph stages their dest trees into the dependent
# packages.
DEPS="zlib bzip2 xz-utils lz4 zstd openssl libgpg-error libevent libpsl"

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../.." && pwd)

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

ARCH=${K630_ARCH:-x86_64}
SYSROOT=${K630_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K630_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K630: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
EVIDENCE=${K630_EVIDENCE:-}
if [ -z "$EVIDENCE" ]; then
    prjmgmt=$(find_up "$root" ravenbsd-prjmgmt) || {
        echo "K630: ravenbsd-prjmgmt not found above $root" >&2
        exit 2
    }
    EVIDENCE=$prjmgmt/tickets/evidence/artifacts/K630
fi
RESULTS=${K630_RESULTS:-$EVIDENCE/results}
DEPS_RESULTS=${K630_DEPS_RESULTS:-$EVIDENCE/deps-results}
OUT=${K630_OUT:-/media/bo/Rustworx/work/k630-build}
WORLD=${K630_WORLD:-$root/libc/ravenlibc/world.toml}
if [ ! -f "$WORLD" ]; then
    echo "K630: missing world manifest $WORLD" >&2
    exit 2
fi
HARNESS=${K630_LIBC_WORLD:-}
HARNESS_REV=${K630_HARNESS_REV:-}
if [ -n "$HARNESS" ]; then
    if [ ! -x "$HARNESS" ]; then
        echo "K630: K630_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    fi
    if [ -z "$HARNESS_REV" ]; then
        echo "K630: K630_HARNESS_REV is required with K630_LIBC_WORLD" >&2
        exit 2
    fi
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

run_harness() {
    if [ -n "$HARNESS" ]; then
        timeout 900 "$HARNESS" "$@"
    else
        timeout 900 cargo run -q -p libc-world -- "$@"
    fi
}

if [ -n "$HARNESS" ]; then
    harness_label=$HARNESS
else
    harness_label="cargo run -q -p libc-world --"
fi

if [ -n "$(git status --porcelain)" ]; then
    echo "K630: working tree is not clean; the sysroot must come from the exact commit" >&2
    exit 2
fi

revision=$(git rev-parse HEAD) || exit 2
printf '%s\n' "$revision" >"$EVIDENCE/revision.txt"
printf 'path=%s\nrevision=%s\nworld=%s\n' \
    "$harness_label" "${HARNESS_REV:-$revision}" "$WORLD" >"$EVIDENCE/harness.txt"

echo "K630: sysroot from $revision ($ARCH)"
timeout 600 cargo xtask libc-pack --arch "$ARCH" >"$EVIDENCE/log/libc-pack.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K630: libc-pack failed (exit $rc); see log/libc-pack.log" >&2
    exit "$rc"
fi
timeout 600 cargo xtask libc-link --arch "$ARCH" >"$EVIDENCE/log/libc-link.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K630: libc-link failed (exit $rc); see log/libc-link.log" >&2
    exit "$rc"
fi
if [ ! -d "$SYSROOT" ]; then
    echo "K630: missing sysroot $SYSROOT" >&2
    exit 2
fi
cat "$(dirname -- "$SYSROOT")/libc.stamp" "$(dirname -- "$SYSROOT")/libc-dso.stamp" \
    >"$EVIDENCE/sysroot-stamp.txt" 2>/dev/null || {
    echo "K630: missing libc stamps next to $SYSROOT" >&2
    exit 2
}

# The wrapper is written by the first harness build, so the header probe runs
# after the dependency loop below.
probe_rc=0

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$EVIDENCE/manifest.tsv"
: >"$EVIDENCE/commands.log"
for package in $PACKAGES; do
    metadata=$PACKAGES_DIR/$package/package.toml
    if [ ! -f "$metadata" ]; then
        echo "K630: missing package metadata $metadata" >&2
        exit 2
    fi
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    if [ -z "$version" ] || [ -z "$url" ] || [ -z "$license" ] || [ -z "$sha256" ] || [ -z "$build" ]; then
        echo "K630: incomplete package metadata $metadata" >&2
        exit 2
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$EVIDENCE/manifest.tsv"
done

build_package() {
    package=$1
    results_dir=$2
    log=$3
    command="$harness_label build $package --arch $ARCH --jobs 1 --host-alias linux --timeout-secs 300 --link dynamic --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $results_dir"
    printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
    run_harness build "$package" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs 300 --link dynamic \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$results_dir" >"$log" 2>&1
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K630: libc-world infrastructure error for $package (exit $rc):" >&2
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
    printf '%s\t%s\texit=%s\n' "$package" "$status" "$rc" | tee -a "$EVIDENCE/results.tsv"
    return 0
}

: >"$EVIDENCE/results.tsv"
: >"$EVIDENCE/deps.tsv"
echo "K630: declared dependencies $DEPS"
for package in $DEPS; do
    build_package "$package" "$DEPS_RESULTS" "$EVIDENCE/log/build-dep-$package.log"
    line=$(tail -n 1 "$EVIDENCE/results.tsv")
    printf '%s\n' "$line" >>"$EVIDENCE/deps.tsv"
done
# The dependency lines are not part of the eleven-package result table.
: >"$EVIDENCE/results.tsv"

if [ -x "$OUT/$ARCH/bin/raven-cc" ]; then
    K630_ARCH="$ARCH" K630_SYSROOT="$SYSROOT" K630_WRAPPER="$OUT/$ARCH/bin/raven-cc" \
        timeout 120 sh "$script_dir/socket-strict-c99.sh" \
        >"$EVIDENCE/log/socket-strict-c99.log" 2>&1
    probe_rc=$?
    if [ "$probe_rc" -ne 0 ]; then
        echo "K630: socket strict-C99 probe failed (exit $probe_rc); see log/socket-strict-c99.log" >&2
    fi
else
    probe_rc=2
    echo "K630: raven-cc wrapper missing at $OUT/$ARCH/bin/raven-cc" >&2
fi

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

printf 'K630: %d of %d security and archive packages built, %d failed\n' \
    "$built" "$EXPECTED" "$failed"
if [ "$built" -eq "$EXPECTED" ] && [ "$failed" -eq 0 ] && [ "$probe_rc" -eq 0 ]; then
    exit 0
fi
exit 1
