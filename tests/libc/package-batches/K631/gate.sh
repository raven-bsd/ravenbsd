#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K631: build the ten network packages against the Raven sysroot built from
# this exact checkout, sequentially, and print one result line per package:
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
#   K631_ARCH      target architecture (default x86_64)
#   K631_SYSROOT   sysroot directory (default build/<arch>/sysroot)
#   K631_PACKAGES  ravenbsd-packages directory (default: discovered upward)
#   K631_EVIDENCE  evidence directory (default: prjmgmt tickets/evidence/artifacts/K631)
#   K631_RESULTS   libc-world results directory (default: <evidence>/results)
#   K631_OUT       private build tree (default: /media/bo/Rustworx/work/k631-build)
#   K631_LIBC_WORLD  prebuilt libc-world binary to use instead of `cargo run`;
#                    pre-integration harness input, paired with K631_HARNESS_REV
#   K631_HARNESS_REV the harness revision recorded when K631_LIBC_WORLD is set
#   K631_WORLD     world manifest for the harness (default: this checkout's
#                    libc/ravenlibc/world.toml)

set -u

PACKAGES="libevent libev libpcap tcpdump iperf3 nmap netcat-openbsd nsd dnsmasq bind9"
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

ARCH=${K631_ARCH:-x86_64}
SYSROOT=${K631_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K631_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K631: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
EVIDENCE=${K631_EVIDENCE:-}
if [ -z "$EVIDENCE" ]; then
    prjmgmt=$(find_up "$root" ravenbsd-prjmgmt) || {
        echo "K631: ravenbsd-prjmgmt not found above $root" >&2
        exit 2
    }
    EVIDENCE=$prjmgmt/tickets/evidence/artifacts/K631
fi
RESULTS=${K631_RESULTS:-$EVIDENCE/results}
OUT=${K631_OUT:-/media/bo/Rustworx/work/k631-build}
STAGE_FROM=${K631_STAGE_FROM:-/media/bo/Rustworx/work/k600-build}
WORLD=${K631_WORLD:-$root/libc/ravenlibc/world.toml}
if [ ! -f "$WORLD" ]; then
    echo "K631: missing world manifest $WORLD" >&2
    exit 2
fi
HARNESS=${K631_LIBC_WORLD:-}
HARNESS_REV=${K631_HARNESS_REV:-}
if [ -n "$HARNESS" ]; then
    if [ ! -x "$HARNESS" ]; then
        echo "K631: K631_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    fi
    if [ -z "$HARNESS_REV" ]; then
        echo "K631: K631_HARNESS_REV is required with K631_LIBC_WORLD" >&2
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
        timeout 1200 "$HARNESS" "$@"
    else
        timeout 1200 cargo run -q -p libc-world -- "$@"
    fi
}

if [ -n "$HARNESS" ]; then
    harness_label=$HARNESS
else
    harness_label="cargo run -q -p libc-world --"
fi

if [ -n "$(git status --porcelain)" ]; then
    echo "K631: working tree is not clean; the sysroot must come from the exact commit" >&2
    exit 2
fi

revision=$(git rev-parse HEAD) || exit 2
printf '%s\n' "$revision" >"$EVIDENCE/revision.txt"
printf 'path=%s\nrevision=%s\nworld=%s\n' "$harness_label" "${HARNESS_REV:-$revision}" "$WORLD" >"$EVIDENCE/harness.txt"

echo "K631: sysroot from $revision ($ARCH)"
timeout 1200 cargo xtask libc-pack --arch "$ARCH" >"$EVIDENCE/log/libc-pack.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K631: libc-pack failed (exit $rc); see log/libc-pack.log" >&2
    exit "$rc"
fi
timeout 1200 cargo xtask libc-link --arch "$ARCH" >"$EVIDENCE/log/libc-link.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K631: libc-link failed (exit $rc); see log/libc-link.log" >&2
    exit "$rc"
fi
if [ ! -d "$SYSROOT" ]; then
    echo "K631: missing sysroot $SYSROOT" >&2
    exit 2
fi
cat "$(dirname -- "$SYSROOT")/libc.stamp" "$(dirname -- "$SYSROOT")/libc-dso.stamp" \
    >"$EVIDENCE/sysroot-stamp.txt" 2>/dev/null || {
    echo "K631: missing libc stamps next to $SYSROOT" >&2
    exit 2
}

# bind9's 64-bit stdatomic link needs libatomic. The candidate sysroot packs the
# libc archives only, so stage the read-only K600 gcc runtime into it and record
# the input. This is a package build input, not a libc change.
: >"$EVIDENCE/staged.tsv"
if [ -n "$STAGE_FROM" ]; then
    libatomic_source=
    for candidate in \
        "$STAGE_FROM/$ARCH/gcc/dest/usr/lib64/libatomic.so.1.2.0" \
        "$STAGE_FROM/$ARCH/gcc/dest/usr/lib/libatomic.so.1.2.0"; do
        if [ -f "$candidate" ]; then
            libatomic_source=$candidate
            break
        fi
    done
    if [ -n "$libatomic_source" ] && [ ! -e "$SYSROOT/usr/lib/libatomic.so.1.2.0" ]; then
        mkdir -p "$SYSROOT/usr/lib" || exit 2
        cp "$libatomic_source" "$SYSROOT/usr/lib/" || exit 2
        ln -sf libatomic.so.1.2.0 "$SYSROOT/usr/lib/libatomic.so.1" || exit 2
        ln -sf libatomic.so.1 "$SYSROOT/usr/lib/libatomic.so" || exit 2
        printf 'libatomic\t%s\t%s\n' "$libatomic_source" "$SYSROOT/usr/lib" >>"$EVIDENCE/staged.tsv"
    fi
fi

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$EVIDENCE/manifest.tsv"
: >"$EVIDENCE/commands.log"
for package in $PACKAGES; do
    metadata=$PACKAGES_DIR/$package/package.toml
    if [ ! -f "$metadata" ]; then
        echo "K631: missing package metadata $metadata" >&2
        exit 2
    fi
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    if [ -z "$version" ] || [ -z "$url" ] || [ -z "$license" ] || [ -z "$sha256" ] || [ -z "$build" ]; then
        echo "K631: incomplete package metadata $metadata" >&2
        exit 2
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$EVIDENCE/manifest.tsv"
done

# Reuse already-built declared dependencies by staging their dest trees into the
# private build tree. Nothing is rebuilt here, and a dependency that is itself in
# the batch is left to the batch so its dest always comes from this sysroot.
stage_dependency() {
    need=$1
    source=$STAGE_FROM/$ARCH/$need/dest
    target=$OUT/$ARCH/$need/dest
    if [ -d "$source" ] && [ ! -d "$target" ]; then
        mkdir -p "$OUT/$ARCH/$need" || exit 2
        cp -R "$source" "$target" || exit 2
        printf 'dependency\t%s\t%s\n' "$source" "$target" >>"$EVIDENCE/staged.tsv"
    fi
}

needs_for() {
    awk -v want="$1" '
        /^\[\[package\]\]/ { if (found) exit; found = 0; next }
        /^name = "/ {
            value = $0
            sub(/^name = "/, "", value)
            sub(/".*$/, "", value)
            if (value == want) found = 1
            next
        }
        found && /^needs = \[/ {
            value = $0
            sub(/^needs = \[/, "", value)
            sub(/\].*$/, "", value)
            gsub(/"/, "", value)
            gsub(/,/, " ", value)
            print value
            exit
        }
    ' "$WORLD"
}

if [ -n "$STAGE_FROM" ]; then
    for package in $PACKAGES; do
        for need in $(needs_for "$package"); do
            case " $PACKAGES " in
                *" $need "*) continue ;;
            esac
            stage_dependency "$need"
        done
    done
fi

: >"$EVIDENCE/results.tsv"
built=0
failed=0
for package in $PACKAGES; do
    log=$EVIDENCE/log/build-$package.log
    command="$harness_label build $package --arch $ARCH --jobs 1 --host-alias linux --timeout-secs 600 --keep --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $RESULTS"
    printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
    run_harness build "$package" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs 600 --keep \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" >"$log" 2>&1
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K631: libc-world infrastructure error for $package (exit $rc):" >&2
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
    if [ "$rc" -eq 0 ] && [ -f "$result" ]; then
        mkdir -p "$EVIDENCE/log/$package"
        cp "$result" "$EVIDENCE/log/$package/result.json"
        for extra in "$RESULTS/$ARCH/undef/$package.undef" "$RESULTS/$ARCH/headers/$package.txt"; do
            if [ -f "$extra" ]; then
                cp "$extra" "$EVIDENCE/log/$package/"
            fi
        done
        if [ -d "$OUT/$ARCH/$package/log" ]; then
            cp -R "$OUT/$ARCH/$package/log/." "$EVIDENCE/log/$package/"
        fi
    fi
    if [ "$rc" -eq 0 ] && [ "$status" = "built" ]; then
        built=$((built + 1))
    else
        failed=$((failed + 1))
    fi
done

printf 'K631: %d of %d network packages built, %d failed\n' "$built" "$EXPECTED" "$failed"
if [ "$built" -eq "$EXPECTED" ] && [ "$failed" -eq 0 ]; then
    exit 0
fi
exit 1
