#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K648: build one named package from the Mel languages/toolchain lane against
# the Raven sysroot built from this exact checkout. Each package gets its own
# `libc-world build <name>` invocation; no --all, subset or multi-name call.
#
#   sh tests/libc/package-lanes/mel/gate.sh [package]
#
# With no argument the four lane packages are built in the fixed order ruby,
# php-cli, rustc-cargo, llvm. With one argument only that package is built. The
# exit status is 0 only when every selected package is `built`.
#
# The link mode is static, matching the K600 rev193 matrix results.
#
# Inputs (read-only, owned by K600): a `libc-world` with `--packages`, the
# frozen world manifest and the owner-supplied sources in ravenbsd-packages/.
# Override paths when needed:
#
#   K648_ARCH         target architecture (default x86_64)
#   K648_SYSROOT      sysroot directory (default build/<arch>/sysroot)
#   K648_PACKAGES     ravenbsd-packages directory (default: discovered upward)
#   K648_EVIDENCE     evidence directory (default: prjmgmt .../K648)
#   K648_RESULTS      libc-world results directory (default: <evidence>/results)
#   K648_OUT          private build tree (default: /media/bo/Rustworx/work/k648-build)
#   K648_STEP_TIMEOUT per build-step cap in seconds (default: 1800)
#   K648_CARGO        cargo command (default: cargo)
#   K648_LIBC_WORLD   prebuilt libc-world binary, read-only pinned K600 input
#   K648_HARNESS_REV  harness revision recorded when K648_LIBC_WORLD is set
#   K648_WORLD        world manifest for the harness (default: this checkout's)

set -u

LANE_PACKAGES="ruby php-cli rustc-cargo llvm"
STEP_TIMEOUT=${K648_STEP_TIMEOUT:-1800}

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

# Print the world row's `needs` list for one package, one name per line. The
# manifest keeps every `needs` array on a single line.
needs_of() {
    awk -v target="$1" '
        $0 == "name = \"" target "\"" { in_row = 1; next }
        in_row && /^name = "/ { in_row = 0 }
        in_row && /^needs = \[/ {
            line = $0
            sub(/^needs = \[/, "", line)
            sub(/\]$/, "", line)
            gsub(/[",]/, " ", line)
            print line
            exit
        }
    ' "$WORLD"
}

# Print the transitive `needs` of one package, breadth first, one pass per depth.
dependency_closure() {
    all=$(needs_of "$1")
    frontier=$all
    while [ -n "$frontier" ]; do
        next=
        for need in $frontier; do
            for sub in $(needs_of "$need"); do
                case " $all " in
                    *" $sub "*) ;;
                    *)
                        all="$all $sub"
                        next="$next $sub"
                        ;;
                esac
            done
        done
        frontier=$next
    done
    printf '%s\n' "$all"
}

# Print the transitive `needs` of one package in staging order: every dependency
# comes before the package that needs it, so a dependency's own dependencies are
# already built when its build starts.
dependency_order() {
    order=
    pending=$(dependency_closure "$1")
    while [ -n "$pending" ]; do
        progressed=0
        next=
        for need in $pending; do
            ready=1
            for sub in $(needs_of "$need"); do
                case " $order " in
                    *" $sub "*) ;;
                    *) ready=0 ;;
                esac
            done
            if [ "$ready" -eq 1 ]; then
                order="$order $need"
                progressed=1
            else
                next="$next $need"
            fi
        done
        if [ "$progressed" -eq 0 ]; then
            echo "K648: dependency cycle among: $pending" >&2
            return 1
        fi
        pending=$next
    done
    printf '%s\n' "$order"
}

selected=
if [ "$#" -gt 1 ]; then
    echo "K648: usage: $0 [package]" >&2
    exit 2
fi
if [ "$#" -eq 1 ]; then
    for package in $LANE_PACKAGES; do
        if [ "$1" = "$package" ]; then
            selected=$1
        fi
    done
    if [ -z "$selected" ]; then
        echo "K648: unknown lane package '$1' (expected one of: $LANE_PACKAGES)" >&2
        exit 2
    fi
else
    selected=$LANE_PACKAGES
fi

ARCH=${K648_ARCH:-x86_64}
SYSROOT=${K648_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K648_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K648: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
EVIDENCE=${K648_EVIDENCE:-}
if [ -z "$EVIDENCE" ]; then
    prjmgmt=$(find_up "$root" ravenbsd-prjmgmt) || {
        echo "K648: ravenbsd-prjmgmt not found above $root" >&2
        exit 2
    }
    EVIDENCE=$prjmgmt/tickets/evidence/artifacts/K648
fi
RESULTS=${K648_RESULTS:-$EVIDENCE/results}
OUT=${K648_OUT:-/media/bo/Rustworx/work/k648-build}
CARGO=${K648_CARGO:-cargo}
WORLD=${K648_WORLD:-$root/libc/ravenlibc/world.toml}
if [ ! -f "$WORLD" ]; then
    echo "K648: missing world manifest $WORLD" >&2
    exit 2
fi
HARNESS=${K648_LIBC_WORLD:-}
HARNESS_REV=${K648_HARNESS_REV:-}
if [ -n "$HARNESS" ]; then
    if [ ! -x "$HARNESS" ]; then
        echo "K648: K648_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    fi
    if [ -z "$HARNESS_REV" ]; then
        echo "K648: K648_HARNESS_REV is required with K648_LIBC_WORLD" >&2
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
    # The harness caps each step at STEP_TIMEOUT; a package can run configure,
    # build and install, so the process backstop must cover all three. The
    # previous fixed 1500 s cap killed the LLVM build mid-step on this host.
    if [ -n "$HARNESS" ]; then
        timeout $((STEP_TIMEOUT * 3 + 300)) "$HARNESS" "$@"
    else
        timeout $((STEP_TIMEOUT * 3 + 300)) "$CARGO" run -q -p libc-world -- "$@"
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
    echo "K648: libc-world --help failed (exit $rc); see log/libc-world-help.txt" >&2
    exit "$rc"
fi
if ! grep -q -- '--packages' "$EVIDENCE/log/libc-world-help.txt"; then
    echo "K648: libc-world in this checkout does not support --packages; the K600 harness is not integrated" >&2
    exit 2
fi

if [ -n "$(git status --porcelain)" ]; then
    echo "K648: working tree is not clean; the sysroot must come from the exact commit" >&2
    exit 2
fi

revision=$(git rev-parse HEAD) || exit 2
printf '%s\n' "$revision" >"$EVIDENCE/revision.txt"
printf 'path=%s\nrevision=%s\nworld=%s\n' "$harness_label" "${HARNESS_REV:-$revision}" "$WORLD" >"$EVIDENCE/harness.txt"

echo "K648: sysroot from $revision ($ARCH)"
timeout 900 "$CARGO" xtask libc-pack --arch "$ARCH" >"$EVIDENCE/log/libc-pack.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K648: libc-pack failed (exit $rc); see log/libc-pack.log" >&2
    exit "$rc"
fi
timeout 900 "$CARGO" xtask libc-link --arch "$ARCH" >"$EVIDENCE/log/libc-link.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K648: libc-link failed (exit $rc); see log/libc-link.log" >&2
    exit "$rc"
fi
if [ ! -d "$SYSROOT" ]; then
    echo "K648: missing sysroot $SYSROOT" >&2
    exit 2
fi
cat "$root/build/$ARCH/libc.stamp" "$root/build/$ARCH/libc-dso.stamp" \
    >"$EVIDENCE/sysroot-stamp.txt" 2>/dev/null || {
    echo "K648: missing libc stamps under build/$ARCH" >&2
    exit 2
}

# rustc-cargo and llvm need the pinned host LLVM 19.1.7 build tools because the
# Debian dfsg rustc tarball strips src/llvm-project. Reuse the K600 lane helper
# instead of duplicating the host build; it prints the directory that contains
# llvm-config and returns the cached host tool tree when it is already built.
for wanted in $selected; do
    case $wanted in
        rustc-cargo|llvm)
            helper=$root/tests/libc/package-lanes/steve/build-llvm.sh
            if [ ! -f "$helper" ]; then
                echo "K648: missing K600 host LLVM helper $helper" >&2
                exit 2
            fi
            llvm_bin=$(timeout 3600 sh "$helper") || exit 2
            LLVM_CONFIG=$llvm_bin/llvm-config
            LLVM_NATIVE_TOOL_DIR=$llvm_bin
            export LLVM_CONFIG LLVM_NATIVE_TOOL_DIR
            if [ "$wanted" = rustc-cargo ]; then
                # The rustc host-tool stage links the host LLVM 19.1.7, which is
                # a libstdc++ build. The harness sets CC/CXX to the Raven libc++
                # wrappers; cc-rs prefers the target-prefixed variables over
                # both, so point the host-target C++ shim at the host compilers
                # to keep one C++ ABI (std::__cxx11) with the host LLVM.
                host_cc=$(command -v cc) || {
                    echo "K648: host cc not found for rustc-cargo" >&2
                    exit 2
                }
                host_cxx=$(command -v c++) || {
                    echo "K648: host c++ not found for rustc-cargo" >&2
                    exit 2
                }
                host_triple_u=$(printf '%s-unknown-linux-gnu' "$ARCH" | tr '-' '_')
                export "CC_$host_triple_u=$host_cc"
                export "CXX_$host_triple_u=$host_cxx"
                printf 'host_cc=%s\nhost_cxx=%s\ntarget=%s\n' \
                    "$host_cc" "$host_cxx" "$host_triple_u" >"$EVIDENCE/host-cxx.txt"
            fi
            break
            ;;
    esac
done

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$EVIDENCE/manifest.tsv"
: >"$EVIDENCE/commands.log"
for package in $selected; do
    metadata=$PACKAGES_DIR/$package/package.toml
    if [ ! -f "$metadata" ]; then
        echo "K648: missing package metadata $metadata" >&2
        exit 2
    fi
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    if [ -z "$version" ] || [ -z "$url" ] || [ -z "$license" ] || [ -z "$sha256" ] || [ -z "$build" ]; then
        echo "K648: incomplete package metadata $metadata" >&2
        exit 2
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$EVIDENCE/manifest.tsv"
done

: >"$EVIDENCE/results.tsv"
built=0
failed=0
for package in $selected; do
    deps=$(dependency_order "$package") || exit 2
    for need in $deps; do
        if [ -d "$OUT/$ARCH/$need/dest" ]; then
            continue
        fi
        log=$EVIDENCE/log/stage-$need.log
        command="$harness_label build $need --arch $ARCH --jobs 1 --host-alias linux --timeout-secs $STEP_TIMEOUT --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $RESULTS --link static --keep"
        printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
        run_harness build "$need" \
            --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$STEP_TIMEOUT" \
            --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
            --out "$OUT" --results "$RESULTS" --link static --keep >"$log" 2>&1
        rc=$?
        if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
            echo "K648: libc-world infrastructure error staging $need for $package (exit $rc):" >&2
            tail -n 5 "$log" >&2
            exit "$rc"
        fi
        status=not-built
        result=$RESULTS/$ARCH/$need.json
        if [ "$rc" -eq 0 ] && [ -f "$result" ]; then
            status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
            if [ -z "$status" ]; then
                status=no-status
            fi
            mkdir -p "$EVIDENCE/log/$need"
            cp "$result" "$EVIDENCE/log/$need/result.json"
        elif [ "$rc" -eq 124 ]; then
            status=timeout
        fi
        if [ "$status" != "built" ]; then
            printf '%s\t%s\texit=%s\n' "$need" "$status" "$rc" | tee -a "$EVIDENCE/results.tsv"
            echo "K648: dependency $need of $package did not build; see log/stage-$need.log" >&2
            exit 1
        fi
    done
    log=$EVIDENCE/log/build-$package.log
    command="$harness_label build $package --arch $ARCH --jobs 1 --host-alias linux --timeout-secs $STEP_TIMEOUT --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $RESULTS --link static --keep"
    printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
    run_harness build "$package" \
        --arch "$ARCH" --jobs 1 --host-alias linux --timeout-secs "$STEP_TIMEOUT" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --link static --keep >"$log" 2>&1
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K648: libc-world infrastructure error for $package (exit $rc):" >&2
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

count=$(printf '%s\n' $selected | wc -l)
printf 'K648: %d of %d languages/toolchain packages built, %d failed\n' "$built" "$count" "$failed"
if [ "$built" -eq "$count" ] && [ "$failed" -eq 0 ]; then
    exit 0
fi
exit 1
