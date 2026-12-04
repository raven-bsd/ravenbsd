#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K633: build the ten build-tool packages against the Raven sysroot built from
# this exact checkout, sequentially, and print one result line per package:
#
#   <package>	<status>	exit=<code>
#
# The exit status is 0 only when all ten packages are `built`. A `libc-world`
# usage or missing-input error (exit 2) and a missing host tool (exit 77) stop
# the run: those are infrastructure failures, not package results. A package
# that fails to build is recorded and the batch continues.
#
# The packages link in the K600 static mode (`--link static`), the same mode
# the K649, K646 and K650 lane gates use. The sysroot packer does not carry the
# C++ runtime or the static dependency prefixes, so the read-only K600 build
# tree supplies them; every staged input is recorded in staged.tsv.
#
# Inputs (all read-only, owned by K600): `libc-world` with `--packages`, the
# filled `libc/ravenlibc/world.toml` manifest, the package sources under
# `ravenbsd-packages/` and the prebuilt C++/dependency prefixes. Override paths
# when needed:
#
#   K633_ARCH      target architecture (default x86_64)
#   K633_SYSROOT   sysroot directory (default build/<arch>/sysroot)
#   K633_PACKAGES  ravenbsd-packages directory (default: discovered upward)
#   K633_EVIDENCE  evidence directory (default: prjmgmt tickets/evidence/artifacts/K633)
#   K633_RESULTS   libc-world results directory (default: <evidence>/results)
#   K633_OUT       private build tree (default: /media/bo/Rustworx/work/k633-build)
#   K633_STAGE     read-only K600 build tree with the C++ and dependency prefixes
#                  (default: /media/bo/Rustworx/work/k600-build)
#   K633_CXX_STAGE read-only tree with the libcxx/libcxxrt/libunwind packages
#                  (default: K633_STAGE)
#   K633_LINK      link mode (default: static, the K600 rev193 matrix)
#   K633_JOBS      make jobs inside one package (default: 8; the measured
#                  K600-118/119 builds use parallel make, the host has 20 CPUs
#                  and the rev510 gate ran under load average 100)
#   K633_LIBC_WORLD  prebuilt libc-world binary to use instead of `cargo run`;
#                    pre-integration harness input, paired with K633_HARNESS_REV
#   K633_HARNESS_REV the harness revision recorded when K633_LIBC_WORLD is set
#   K633_WORLD     world manifest for the harness (default: this checkout's
#                    libc/ravenlibc/world.toml)
#   K633_TIMEOUT_SECS / K633_LLVM_TIMEOUT_SECS / K633_GCC_TIMEOUT_SECS /
#   K633_CMAKE_TIMEOUT_SECS / K633_JSON_C_TIMEOUT_SECS  per-step cap
#                    (defaults: llvm 5400, gcc 3600, cmake 3000, json-c 3000,
#                    the rest 1800; measured under the shared host load average
#                    100, where the rev510 llvm/gcc/cmake steps outran the
#                    earlier 900-2700 caps)

set -u

PACKAGES="llvm gcc binutils cmake ninja ncurses libedit libxml2 expat json-c"
EXPECTED=10
# Dependencies the K600 stage carries only as shared objects. The static gate
# builds them from the frozen inputs so the static package link can resolve
# them; each is a separate single-package invocation.
STATIC_DEPS="gmp mpfr mpc xz-utils readline"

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

ARCH=${K633_ARCH:-x86_64}
SYSROOT=${K633_SYSROOT:-$root/build/$ARCH/sysroot}
PACKAGES_DIR=${K633_PACKAGES:-}
if [ -z "$PACKAGES_DIR" ]; then
    PACKAGES_DIR=$(find_up "$root" ravenbsd-packages) || {
        echo "K633: ravenbsd-packages not found above $root" >&2
        exit 2
    }
fi
EVIDENCE=${K633_EVIDENCE:-}
if [ -z "$EVIDENCE" ]; then
    prjmgmt=$(find_up "$root" ravenbsd-prjmgmt) || {
        echo "K633: ravenbsd-prjmgmt not found above $root" >&2
        exit 2
    }
    EVIDENCE=$prjmgmt/tickets/evidence/artifacts/K633
fi
RESULTS=${K633_RESULTS:-$EVIDENCE/results}
OUT=${K633_OUT:-/media/bo/Rustworx/work/k633-build}
STAGE=${K633_STAGE:-/media/bo/Rustworx/work/k600-build}
CXX_STAGE=${K633_CXX_STAGE:-$STAGE}
LINK=${K633_LINK:-static}
JOBS=${K633_JOBS:-8}
WORLD=${K633_WORLD:-$root/libc/ravenlibc/world.toml}
if [ ! -f "$WORLD" ]; then
    echo "K633: missing world manifest $WORLD" >&2
    exit 2
fi
HARNESS=${K633_LIBC_WORLD:-}
HARNESS_REV=${K633_HARNESS_REV:-}
if [ -n "$HARNESS" ]; then
    if [ ! -x "$HARNESS" ]; then
        echo "K633: K633_LIBC_WORLD=$HARNESS is not executable" >&2
        exit 2
    fi
    if [ -z "$HARNESS_REV" ]; then
        echo "K633: K633_HARNESS_REV is required with K633_LIBC_WORLD" >&2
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

harness_timeout=1200
run_harness() {
    if [ -n "$HARNESS" ]; then
        timeout "$harness_timeout" "$HARNESS" "$@"
    else
        timeout "$harness_timeout" cargo run -q -p libc-world -- "$@"
    fi
}

if [ -n "$HARNESS" ]; then
    harness_label=$HARNESS
else
    harness_label="cargo run -q -p libc-world --"
fi

if [ -n "$(git status --porcelain)" ]; then
    echo "K633: working tree is not clean; the sysroot must come from the exact commit" >&2
    exit 2
fi

revision=$(git rev-parse HEAD) || exit 2
printf '%s\n' "$revision" >"$EVIDENCE/revision.txt"
printf 'path=%s\nrevision=%s\nworld=%s\n' "$harness_label" "${HARNESS_REV:-$revision}" "$WORLD" >"$EVIDENCE/harness.txt"

echo "K633: sysroot from $revision ($ARCH)"
timeout 600 cargo xtask libc-pack --arch "$ARCH" >"$EVIDENCE/log/libc-pack.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K633: libc-pack failed (exit $rc); see log/libc-pack.log" >&2
    exit "$rc"
fi
timeout 600 cargo xtask libc-link --arch "$ARCH" >"$EVIDENCE/log/libc-link.log" 2>&1
rc=$?
if [ "$rc" -ne 0 ]; then
    echo "K633: libc-link failed (exit $rc); see log/libc-link.log" >&2
    exit "$rc"
fi
if [ ! -d "$SYSROOT" ]; then
    echo "K633: missing sysroot $SYSROOT" >&2
    exit 2
fi
cat "$(dirname -- "$SYSROOT")/libc.stamp" "$(dirname -- "$SYSROOT")/libc-dso.stamp" \
    >"$EVIDENCE/sysroot-stamp.txt" 2>/dev/null || {
    echo "K633: missing libc stamps next to $SYSROOT" >&2
    exit 2
}

# The sysroot packer does not carry the C++ runtime (K600-T01) or the static
# dependency prefixes. Stage them from the read-only K600 build tree, exactly
# as the other package lanes do, and record every input.
: >"$EVIDENCE/staged.tsv"
for item in libcxx libcxxrt libunwind; do
    source=$CXX_STAGE/$ARCH/$item/dest/usr
    if [ ! -d "$source" ]; then
        echo "K633: missing C++ runtime input $source; set K633_CXX_STAGE" >&2
        exit 2
    fi
done
mkdir -p "$SYSROOT/usr/include" "$SYSROOT/usr/lib"
cp -a "$CXX_STAGE/$ARCH/libcxx/dest/usr/include/c++" "$SYSROOT/usr/include/"
cp -a "$CXX_STAGE/$ARCH/libcxxrt/dest/usr/include/c++/v1/cxxabi.h" \
    "$SYSROOT/usr/include/c++/v1/"
printf 'cxx\t%s\t%s\n' "$CXX_STAGE" "$SYSROOT/usr/include/c++" >>"$EVIDENCE/staged.tsv"
for archive in libc++.a libcxxrt.a libunwind.a; do
    source=
    for candidate in \
        "$CXX_STAGE/$ARCH/libcxx/dest/usr/lib/$archive" \
        "$CXX_STAGE/$ARCH/libcxxrt/dest/usr/lib/$archive" \
        "$CXX_STAGE/$ARCH/libunwind/dest/usr/lib/$archive" \
        "$STAGE/$ARCH/sysroot-static/usr/lib/$archive"; do
        if [ -f "$candidate" ]; then
            source=$candidate
            break
        fi
    done
    if [ -z "$source" ]; then
        echo "K633: missing static C++ runtime $archive; set K633_STAGE" >&2
        exit 2
    fi
    cp -a "$source" "$SYSROOT/usr/lib/$archive"
    printf 'archive\t%s\t%s\n' "$source" "$SYSROOT/usr/lib" >>"$EVIDENCE/staged.tsv"
done

# Dependency prefixes are read from <out>/<arch>/<name>/dest by the harness.
for dep in openssl ncurses zlib python3; do
    source=$STAGE/$ARCH/$dep/dest
    if [ ! -d "$source" ]; then
        continue
    fi
    if [ ! -d "$OUT/$ARCH/$dep/dest" ]; then
        mkdir -p "$OUT/$ARCH/$dep"
        cp -R "$source" "$OUT/$ARCH/$dep/dest"
    fi
    printf 'dependency\t%s\t%s\n' "$source" "$OUT/$ARCH/$dep/dest" >>"$EVIDENCE/staged.tsv"
done

# LLVM needs the pinned native tablegen tools; GCC's target libraries need a
# host-native GCC. Both helpers cache their result in the K600 build tree.
llvm_bin=
gcc_bin=
if [ -x "$STAGE/host-llvm/19.1.7/bin/llvm-config" ]; then
    llvm_bin=$STAGE/host-llvm/19.1.7/bin
fi
if [ -x "$STAGE/host-gcc/bin/raven-gcc-build-cc" ]; then
    gcc_bin=$STAGE/host-gcc/bin
fi

# Build the static dependency prefixes the K600 stage carries as `.so` only.
# Each dependency is one named `libc-world build` invocation in the frozen
# input, so the static gate never links a shared-only prefix.
: >"$EVIDENCE/commands.log"
: >"$EVIDENCE/dependencies.tsv"
for dep in $STATIC_DEPS; do
    dep_log=$EVIDENCE/log/build-$dep.log
    dep_timeout=${K633_DEP_TIMEOUT_SECS:-900}
    harness_timeout=$((dep_timeout + 300))
    command="$harness_label build $dep --arch $ARCH --jobs $JOBS --host-alias linux --timeout-secs $dep_timeout --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $RESULTS --link $LINK --keep"
    printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
    run_harness build "$dep" \
        --arch "$ARCH" --jobs "$JOBS" --host-alias linux --timeout-secs "$dep_timeout" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --link "$LINK" --keep >"$dep_log" 2>&1
    rc=$?
    status=not-built
    result=$RESULTS/$ARCH/$dep.json
    if [ "$rc" -eq 0 ] && [ -f "$result" ]; then
        status=$(grep -o '"status": *"[^"]*"' "$result" | head -n 1 | cut -d '"' -f 4)
    elif [ "$rc" -eq 124 ]; then
        status=timeout
    fi
    printf '%s\t%s\texit=%s\n' "$dep" "$status" "$rc" | tee -a "$EVIDENCE/dependencies.tsv"
    if [ "$rc" -ne 0 ] || [ "$status" != "built" ]; then
        echo "K633: static dependency $dep failed (exit $rc, status $status); see log/build-$dep.log" >&2
        exit 1
    fi
done

printf 'package\tversion\turl\tlicense\tsha256\tbuild\n' >"$EVIDENCE/manifest.tsv"
for package in $PACKAGES; do
    metadata=$PACKAGES_DIR/$package/package.toml
    if [ ! -f "$metadata" ]; then
        echo "K633: missing package metadata $metadata" >&2
        exit 2
    fi
    version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    url=$(sed -n 's/^url = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    license=$(sed -n 's/^license = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    sha256=$(sed -n 's/^sha256 = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    build=$(sed -n 's/^build = "\(.*\)"$/\1/p' "$metadata" | head -n 1)
    if [ -z "$version" ] || [ -z "$url" ] || [ -z "$license" ] || [ -z "$sha256" ] || [ -z "$build" ]; then
        echo "K633: incomplete package metadata $metadata" >&2
        exit 2
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$package" "$version" "$url" "$license" "$sha256" "$build" >>"$EVIDENCE/manifest.tsv"
done

: >"$EVIDENCE/results.tsv"
built=0
failed=0
for package in $PACKAGES; do
    case $package in
        llvm)
            package_timeout=${K633_LLVM_TIMEOUT_SECS:-5400}
            if [ -z "$llvm_bin" ]; then
                echo "K633: missing native LLVM tablegen tools under $STAGE/host-llvm" >&2
                exit 2
            fi
            LLVM_NATIVE_TOOL_DIR=$llvm_bin
            LLVM_CONFIG=$llvm_bin/llvm-config
            export LLVM_NATIVE_TOOL_DIR LLVM_CONFIG
            ;;
        gcc)
            package_timeout=${K633_GCC_TIMEOUT_SECS:-3600}
            if [ -z "$gcc_bin" ]; then
                echo "K633: missing host GCC build compiler under $STAGE/host-gcc" >&2
                exit 2
            fi
            CC_FOR_TARGET=$gcc_bin/raven-gcc-build-cc
            CXX_FOR_TARGET=$gcc_bin/raven-gcc-build-c++
            GCC_FOR_TARGET=$CC_FOR_TARGET
            GFORTRAN_FOR_TARGET=$gcc_bin/raven-gcc-build-gfortran
            F77_FOR_TARGET=$GFORTRAN_FOR_TARGET
            FC_FOR_TARGET=$GFORTRAN_FOR_TARGET
            OBJC_FOR_TARGET=$gcc_bin/raven-gcc-build-objc
            export CC_FOR_TARGET CXX_FOR_TARGET GCC_FOR_TARGET \
                GFORTRAN_FOR_TARGET F77_FOR_TARGET FC_FOR_TARGET OBJC_FOR_TARGET
            ;;
        cmake)
            package_timeout=${K633_CMAKE_TIMEOUT_SECS:-3000}
            ;;
        json-c)
            package_timeout=${K633_JSON_C_TIMEOUT_SECS:-3000}
            ;;
        *)
            package_timeout=${K633_TIMEOUT_SECS:-1800}
            ;;
    esac
    harness_timeout=$((package_timeout + 600))
    log=$EVIDENCE/log/build-$package.log
    command="$harness_label build $package --arch $ARCH --jobs $JOBS --host-alias linux --timeout-secs $package_timeout --world $WORLD --sysroot $SYSROOT --packages $PACKAGES_DIR --out $OUT --results $RESULTS --link $LINK --keep"
    printf '%s\n' "$command" >>"$EVIDENCE/commands.log"
    run_harness build "$package" \
        --arch "$ARCH" --jobs "$JOBS" --host-alias linux --timeout-secs "$package_timeout" \
        --world "$WORLD" --sysroot "$SYSROOT" --packages "$PACKAGES_DIR" \
        --out "$OUT" --results "$RESULTS" --link "$LINK" --keep >"$log" 2>&1
    rc=$?
    if [ "$rc" -eq 2 ] || [ "$rc" -eq 77 ]; then
        echo "K633: libc-world infrastructure error for $package (exit $rc):" >&2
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

printf 'K633: %d of %d build-tool packages built, %d failed\n' "$built" "$EXPECTED" "$failed"
if [ "$built" -eq "$EXPECTED" ] && [ "$failed" -eq 0 ]; then
    exit 0
fi
exit 1
