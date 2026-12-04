#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Self-test for the K633 build-tool batch gate. A stub harness stands in for
# `libc-world` so the gate contract is exercised without building the ten real
# packages:
#
#   * all ten built rows exit 0 and every package is invoked once;
#   * every invocation carries the K600 static link mode;
#   * one failed package exits 1 and still prints the red row;
#   * missing package metadata fails closed (exit 2);
#   * removing `--link static` is detected (mutation).
#
# Only the external compiler/harness interface is stubbed; the gate logic,
# result parsing and exit codes under test are the real gate.sh.

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
gate=$script_dir/gate.sh
tmp=$(mktemp -d "${TMPDIR:-/tmp}/k633-selftest.XXXXXX") || exit 2
trap 'rm -rf "$tmp"' EXIT INT TERM

packages="llvm gcc binutils cmake ninja ncurses libedit libxml2 expat json-c"
failures=0

check() {
    label=$1
    expected=$2
    actual=$3
    if [ "$actual" -eq "$expected" ]; then
        echo "PASS: $label (exit $actual)"
    else
        echo "FAIL: $label (expected exit $expected, got $actual)"
        failures=$((failures + 1))
    fi
}

make_fixture() {
    root=$1
    mkdir -p "$root/tests/libc/package-batches/K633" \
        "$root/build/x86_64/sysroot/usr/include" \
        "$root/build/x86_64/sysroot/usr/lib" \
        "$root/libc/ravenlibc" \
        "$root/ravenbsd-packages" \
        "$root/stage/x86_64/sysroot-static/usr/lib" \
        "$root/bin"
    cp "$gate" "$root/tests/libc/package-batches/K633/gate.sh" || exit 2
    : >"$root/libc/ravenlibc/world.toml"
    : >"$root/build/x86_64/libc.stamp"
    : >"$root/build/x86_64/libc-dso.stamp"
    : >"$root/bin/ld.lld"
    chmod +x "$root/bin/ld.lld"
    for item in libcxx libcxxrt libunwind; do
        mkdir -p "$root/stage/x86_64/$item/dest/usr/lib" \
            "$root/stage/x86_64/$item/dest/usr/include/c++/v1"
    done
    : >"$root/stage/x86_64/libcxxrt/dest/usr/include/c++/v1/cxxabi.h"
    mkdir -p "$root/stage/host-llvm/19.1.7/bin" "$root/stage/host-gcc/bin"
    : >"$root/stage/host-llvm/19.1.7/bin/llvm-config"
    : >"$root/stage/host-gcc/bin/raven-gcc-build-cc"
    for tool in raven-gcc-build-c++ raven-gcc-build-gfortran raven-gcc-build-objc; do
        : >"$root/stage/host-gcc/bin/$tool"
    done
    chmod +x "$root/stage/host-llvm/19.1.7/bin/llvm-config" \
        "$root/stage/host-gcc/bin/"raven-gcc-build-*
    for archive in libc++.a libcxxrt.a libunwind.a; do
        : >"$root/stage/x86_64/sysroot-static/usr/lib/$archive"
    done
    for package in $packages; do
        mkdir -p "$root/ravenbsd-packages/$package"
        cat >"$root/ravenbsd-packages/$package/package.toml" <<EOF
name = "$package"
version = "1.0"
url = "https://example.invalid/$package.tar.gz"
license = "BSD-3-Clause"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
build = "ac"
EOF
    done
    cat >"$root/bin/cargo" <<'EOF'
#!/bin/sh
for arg in "$@"; do
    if [ "$arg" = xtask ]; then
        exit 0
    fi
done
exit 0
EOF
    chmod +x "$root/bin/cargo"
    cat >"$root/harness" <<'EOF'
#!/bin/sh
package=
results=
arch=
link=
previous=
for value in "$@"; do
    case $previous in
        --results) results=$value ;;
        --arch) arch=$value ;;
        --link) link=$value ;;
    esac
    if [ "$previous" = build ]; then
        package=$value
    fi
    previous=$value
done
if [ -n "${K633_STUB_LOG:-}" ]; then
    printf '%s\t%s\n' "$package" "$link" >>"$K633_STUB_LOG"
fi
mkdir -p "$results/$arch"
if [ "${K633_STUB_FAIL_PACKAGE:-}" = "$package" ]; then
    printf '{"name": "%s", "status": "failed"}\n' "$package" >"$results/$arch/$package.json"
else
    printf '{"name": "%s", "status": "built"}\n' "$package" >"$results/$arch/$package.json"
fi
exit 0
EOF
    chmod +x "$root/harness"
    git -C "$root" init -q || exit 2
    git -C "$root" -c user.name=K633 -c user.email=k633@invalid add -A || exit 2
    git -C "$root" -c user.name=K633 -c user.email=k633@invalid commit -qm fixture || exit 2
}

run_gate() {
    root=$1
    out=$2
    log=$3
    shift 3
    env PATH="$root/bin:$PATH" \
        K633_EVIDENCE="$root/evidence" \
        K633_RESULTS="$root/results" \
        K633_OUT="$out" \
        K633_STAGE="$root/stage" \
        K633_CXX_STAGE="$root/stage" \
        K633_LIBC_WORLD="$root/harness" \
        K633_HARNESS_REV=fixture \
        "$@" sh "$root/tests/libc/package-batches/K633/gate.sh" >"$log" 2>&1
}

# Green: all ten built.
root=$tmp/green
make_fixture "$root"
: >"$tmp/green.log"
K633_STUB_LOG=$tmp/green.log run_gate "$root" "$tmp/green-out" "$tmp/green-gate.log"
check "ten packages and five static dependencies exit 0" 0 "$?"
check "one single-package build per selection" 15 "$(wc -l <"$tmp/green.log" | tr -d ' ')"
check "every selection is invoked once" 15 "$(cut -f1 "$tmp/green.log" | sort -u | wc -l | tr -d ' ')"
check "every build uses the static link mode" 15 "$(grep -c 'static$' "$tmp/green.log" | tr -d ' ')"

# Red: one failed package.
root=$tmp/red
make_fixture "$root"
K633_STUB_FAIL_PACKAGE=cmake run_gate "$root" "$tmp/red-out" "$tmp/red-gate.log"
check "one failed package exits 1" 1 "$?"
grep -q '^cmake[[:space:]]*failed' "$root/evidence/results.tsv" \
    && echo "PASS: failed package row is printed" \
    || { echo "FAIL: failed package row is missing"; failures=$((failures + 1)); }

# Fail closed: missing package metadata.
root=$tmp/missing
make_fixture "$root"
rm -f "$root/ravenbsd-packages/json-c/package.toml"
git -C "$root" -c user.name=K633 -c user.email=k633@invalid commit -qam missing || exit 2
run_gate "$root" "$tmp/missing-out" "$tmp/missing-gate.log"
check "missing package metadata fails closed" 2 "$?"

# Mutation: remove the static link mode from a copy of the gate.
root=$tmp/mutation
make_fixture "$root"
sed 's/ --link "\$LINK" --keep/ --keep/' "$gate" >"$root/tests/libc/package-batches/K633/gate.sh"
git -C "$root" -c user.name=K633 -c user.email=k633@invalid commit -qam mutation >/dev/null 2>&1 || true
: >"$tmp/mutation.log"
K633_STUB_LOG=$tmp/mutation.log run_gate "$root" "$tmp/mutation-out" "$tmp/mutation-gate.log"
links=$(grep -c 'static$' "$tmp/mutation.log" | tr -d ' ')
if [ "$links" -eq 0 ]; then
    echo "PASS: mutation without --link static is detected (0 static invocations)"
else
    echo "FAIL: mutation without --link static is detected ($links static invocations)"
    failures=$((failures + 1))
fi

echo "K633 gate self-test: $failures failure(s)"
if [ "$failures" -ne 0 ]; then
    exit 1
fi
exit 0
