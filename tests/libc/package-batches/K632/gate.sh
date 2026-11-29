#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K632: build the ten service/language packages against the Raven sysroot
# built from this exact checkout, sequentially, and print one result line per
# package:
#
#   <package>	<status>	exit=<code>
#
# The exit status is 0 only when all ten packages are `built`. A `libc-world`
# usage or missing-input error (exit 2) and a missing host tool (exit 77) stop
# the run: those are infrastructure failures, not package results. A package
# that fails to build is recorded and the batch continues.
#
# Inputs (all read-only, owned by K600): `libc-world` with `--packages`, the
# filled `libc/ravenlibc/world.toml` manifest and the owner-supplied sources
# under `ravenbsd-packages/`. Override paths when needed:
#
#   K632_ARCH      target architecture (default x86_64)
#   K632_SYSROOT   sysroot directory (default build/<arch>/sysroot)
#   K632_PACKAGES  ravenbsd-packages directory (default: discovered upward)
#   K632_EVIDENCE  evidence directory (default: prjmgmt tickets/evidence/artifacts/K632)
#   K632_RESULTS   libc-world results directory (default: <evidence>/results)
#   K632_OUT       private build tree (default: /media/bo/Rustworx/work/k632-build)
#   K632_CARGO     cargo command (default: cargo)
#   K632_LIBC_WORLD prebuilt libc-world binary to use instead of `cargo run`;
#                  pre-integration harness input, paired with K632_HARNESS_REV
#   K632_HARNESS_REV the harness revision recorded when K632_LIBC_WORLD is set
#   K632_WORLD     world manifest for the harness (default: this checkout's
#                  libc/ravenlibc/world.toml)

set -u

PACKAGES="nginx haproxy mosquitto rsync python3 perl luajit ruby php-cli rustc-cargo"
EXPECTED=10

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

ARCH=${K632_ARCH:-x86_64}
SYSROOT=${K632_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K632_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K632: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
EVIDENCE=${K632_EVIDENCE:-}
if [ -z "$EVIDENCE" ]; then
    prjmgmt=$(find_up "$root" ravenbsd-prjmgmt) || {
        echo "K632: ravenbsd-prjmgmt not found above $root" >&2
        exit 2
    }
    EVIDENCE=$prjmgmt/tickets/evidence/artifacts/K632
fi
RESULTS=${K632_RESULTS:-$EVIDENCE/results}
OUT=${K632_OUT:-/media/bo/Rustworx/work/k632-build}
CARGO=${K632_CARGO:-cargo}
WORLD=${K632_WORLD:-$root/libc/ravenlibc/world.toml}
if [ ! -f "$WORLD" ]; then
    echo "K632: missing world manifest $WORLD" >&2
    exit 2
fi
HARNESS=${K632_LIBC_WORLD:-}
HARNESS_REV=${K632_HARNESS_REV:-}
if [ -n "$HARNESS" ]; then
    if [ ! -x "$HARNESS" ]; then
        echo "K632: K632_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    fi
    if [ -z "$HARNESS_REV" ]; then
        echo "K632: K632_HARNESS_REV is required with K632_LIBC_WORLD" >&2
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

mkdir -p "$OUT" "$RESULTS" "$EVIDENCE/log" || exit 2
cd "$root" || exit 2

run_harness() {
    if [ -n "$HARNESS" ]; then
        timeout 900 "$HARNESS" "$@"
    else
        timeout 900 "$CARGO" run -q -p libc-world -- "$@"
    fi
}

if [ -n "$HARNESS" ]; then
    harness_label=$HARNESS
else
    harness_label="$CARGO run -q -p libc-world --"
fi

# The gate depends on the K600 harness interface: an integrated `libc-world`
# reads the per-package layout through --packages. Fail closed when this
# checkout has only the placeholder-era harness.
if [ -n "$HARNESS" ]; then
    timeout 60 "$HARNESS" --help >"$EVIDENCE/log/libc-world-help.txt" 2>&1
else
    timeout 60 "$CARGO" run -q -p libc-world -- --help >"$EVIDENCE/log/libc-world-help.txt" 2>&1
fi
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K632: libc-world --help failed (exit $rc); see log/libc-world-help.txt" >&2
    exit "$rc"
fi
if ! grep -q -- '--packages' "$EVIDENCE/log/libc-world-help.txt"; then
    echo "K632: libc-world in this checkout does not support --packages; the K600 harness is not integrated" >&2
    exit 2
fi

if [ -n "$(git status --porcelain)" ]; then
    echo "K632: working tree is not clean; the sysroot must come from the exact commit" >&2
    exit 2
fi

revision=$(git rev-parse HEAD) || exit 2
printf '%s\n' "$revision" >"$EVIDENCE/revision.txt"
printf 'path=%s\nrevision=%s\nworld=%s\n' "$harness_label" "${HARNESS_REV:-$revision}" "$WORLD" >"$EVIDENCE/harness.txt"

echo "K632: sysroot from $revision ($ARCH)"
timeout 600 "$CARGO" xtask libc-pack --arch "$ARCH" >"$EVIDENCE/log/libc-pack.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K632: libc-pack failed (exit $rc); see log/libc-pack.log" >&2
    exit "$rc"
fi
timeout 600 "$CARGO" xtask libc-link --arch "$ARCH" >"$EVIDENCE/log/libc-link.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K632: libc-link failed (exit $rc); see log/libc-link.log" >&2
    exit "$rc"
fi
if [ ! -d "$SYSROOT" ]; then
    echo "K632: missing sysroot $SYSROOT" >&2
    exit 2
fi
cat "$root/build/$ARCH/libc.stamp" "$root/build/$ARCH/libc-dso.stamp" \
    >"$EVIDENCE/sysroot-stamp.txt" 2>/dev/null || {
    echo "K632: missing libc stamps under build/$ARCH" >&2
    exit 2
}

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$EVIDENCE/manifest.tsv"
: >"$EVIDENCE/commands.log"
for package in $PACKAGES; do
    metadata=$PACKAGES_DIR/$package/package.toml
    if [ ! -f "$metadata" ]; then
        echo "K632: missing package metadata $metadata" >&2
        exit 2
    fi
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    if [ -z "$version" ] || [ -z "$url" ] || [ -z "$license" ] || [ -z "$sha256" ] || [ -z "$build" ]; then
        echo "K632: incomplete package metadata $metadata" >&2
        exit 2
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$EVIDENCE/manifest.tsv"
done

: >"$EVIDENCE/results.tsv"
built=0
failed=0
for package in $PACKAGES; do
    log=$EVIDENCE/log/build-$package.log
    command="$harness_label build $package --arch $ARCH --jobs 1 --host-alias linux --timeout-secs 300 --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $RESULTS"
    printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
    run_harness build "$package" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs 300 \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" >"$log" 2>&1
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K632: libc-world infrastructure error for $package (exit $rc):" >&2
        tail -n 5 "$log" >&2
        exit "$rc"
    fi
    status=not-built
    result=$RESULTS/$ARCH/$package.json
    if [ "$rc" -eq 0 ] && [ -f "$result" ]; then
        status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
        if [ -z "$status" ]; then
            status=no-status
        fi
    elif [ "$rc" -eq 124 ]; then
        status=timeout
    fi
    printf '%s\t%s\texit=%s\n' "$package" "$status" "$rc" | tee -a "$EVIDENCE/results.tsv"
    if [ "$rc" -eq 0 ] && [ "$status" = "built" ]; then
        built=$((built + 1))
    else
        failed=$((failed + 1))
    fi
done

printf 'K632: %d of %d service/language packages built, %d failed\n' "$built" "$EXPECTED" "$failed"
if [ "$built" -eq "$EXPECTED" ] && [ "$failed" -eq 0 ]; then
    exit 0
fi
exit 1
