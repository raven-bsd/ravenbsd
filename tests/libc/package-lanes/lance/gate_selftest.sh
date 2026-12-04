#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Self-test for the K642 single-package lane gate. It uses a stub cargo command
# so the gate contract is exercised without building the five real packages:
#
#   * a checkout without the K600 `--packages` interface fails closed (exit 2);
#   * one built package exits 0 and invokes exactly one single-package build;
#   * the declared ncurses dependency is built once before the lane packages;
#   * one failed package exits 1 and prints the red row;
#   * an unknown package name fails closed (exit 2);
#   * a toybox status without the retained binary is a red row (exit 1);
#   * the default order invokes five separate single-package builds;
#   * missing package metadata fails closed (exit 2).
#
# The stub only imitates the external cargo/libc-world interface; the gate
# logic, exit codes and result parsing under test are the real gate.sh.

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
gate=$script_dir/gate.sh
tmp=$(mktemp -d "${TMPDIR:-/tmp}/k642-selftest.XXXXXX") || exit 2
tmp_evidence=$(mktemp -d "${TMPDIR:-/tmp}/k642-selftest-evidence.XXXXXX") || exit 2
trap 'rm -rf "$tmp" "$tmp_evidence"' EXIT INT TERM

lane_packages="gzip mksh toybox procps-ng psmisc"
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

# Isolated product-root copy: gate resolves ../../../.. to this directory.
mkdir -p "$tmp/tests/libc/package-lanes/lance" \
    "$tmp/tests/libc/package-batches/K629/harness-overlay/toybox" \
    "$tmp/build/x86_64/sysroot" \
    "$tmp/libc/ravenlibc" \
    "$tmp/ravenbsd-packages" \
    "$tmp/bin"
cp "$gate" "$tmp/tests/libc/package-lanes/lance/gate.sh" || exit 2
: >"$tmp/tests/libc/package-batches/K629/world.k629.toml"
: >"$tmp/tests/libc/package-batches/K629/harness-overlay/toybox/0001-fixture.patch"
: >"$tmp/libc/ravenlibc/world.toml"
: >"$tmp/build/x86_64/libc.stamp"
: >"$tmp/build/x86_64/libc-dso.stamp"
: >"$tmp/bin/ld.lld"
chmod +x "$tmp/bin/ld.lld"
for package in $lane_packages ncurses; do
    mkdir -p "$tmp/ravenbsd-packages/$package"
    cat >"$tmp/ravenbsd-packages/$package/package.toml" <<EOF
name = "$package"
version = "1.0"
url = "https://example.invalid/$package.tar.gz"
license = "BSD-3-Clause"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
build = "ac"
EOF
done
git -C "$tmp" init -q || exit 2
git -C "$tmp" -c user.name=K642 -c user.email=k642@invalid add -A || exit 2
git -C "$tmp" -c user.name=K642 -c user.email=k642@invalid commit -qm fixture || exit 2

cat >"$tmp/bin/libc-world" <<'EOF'
#!/bin/sh
if [ "${1:-}" = "--help" ]; then
    if [ "${K642_STUB_NO_PACKAGES:-0}" = 1 ]; then
        echo "libc-world build [--tarballs DIR]"
    else
        echo "libc-world build [--packages DIR]"
    fi
    exit 0
fi
if [ "${1:-}" = "build" ]; then
    package=$2
    results=
    arch=
    out=
    previous=
    for value in "$@"; do
        case $previous in
            --results) results=$value ;;
            --arch) arch=$value ;;
            --out) out=$value ;;
        esac
        previous=$value
    done
    if [ -n "${K642_STUB_LOG:-}" ]; then
        printf '%s\n' "$package" >>"$K642_STUB_LOG"
    fi
    mkdir -p "$results/$arch"
    if [ "${K642_STUB_FAIL_PACKAGE:-}" = "$package" ]; then
        printf '{"name": "%s", "status": "failed"}\n' "$package" >"$results/$arch/$package.json"
    else
        printf '{"name": "%s", "status": "built"}\n' "$package" >"$results/$arch/$package.json"
        if [ "$package" = toybox ] && [ "${K642_STUB_NO_TOYBOX_BINARY:-0}" != 1 ]; then
            mkdir -p "$out/$arch/toybox/src"
            printf 'bin\n' >"$out/$arch/toybox/src/toybox"
        fi
    fi
    exit 0
fi
exit 0
EOF

cat >"$tmp/bin/cargo" <<'EOF'
#!/bin/sh
exit 0
EOF
chmod +x "$tmp/bin/libc-world" "$tmp/bin/cargo"
mkdir -p "$tmp/target/debug"
cp "$tmp/bin/libc-world" "$tmp/target/debug/libc-world"
chmod +x "$tmp/target/debug/libc-world"
git -C "$tmp" -c user.name=K642 -c user.email=k642@invalid add -A || exit 2
git -C "$tmp" -c user.name=K642 -c user.email=k642@invalid commit -qm fixture-stub || exit 2

run_gate() {
    label=$1
    no_packages=${2:-0}
    fail_package=${3:-}
    package_arg=${4:-}
    no_toybox_binary=${5:-0}
    evidence=$tmp_evidence/$label
    : >"$tmp_evidence/$label.calls"
    env PATH=$tmp/bin:$PATH \
        K642_ARCH=x86_64 \
        K642_SYSROOT=$tmp/build/x86_64/sysroot \
        K642_PACKAGES=$tmp/ravenbsd-packages \
        K642_EVIDENCE=$evidence \
        K642_RESULTS=$evidence/results \
        K642_OUT=$tmp_evidence/out-$label \
        K642_CARGO=$tmp/bin/cargo \
        K642_STUB_NO_PACKAGES=$no_packages \
        K642_STUB_FAIL_PACKAGE=$fail_package \
        K642_STUB_NO_TOYBOX_BINARY=$no_toybox_binary \
        K642_STUB_LOG=$tmp_evidence/$label.calls \
        sh "$tmp/tests/libc/package-lanes/lance/gate.sh" $package_arg \
        >"$tmp_evidence/$label.log" 2>&1
}

run_gate no-harness 1
check "missing --packages fails closed" 2 $?
grep -q "K600 harness is not integrated" "$tmp_evidence/no-harness.log" \
    && echo "PASS: missing harness names the K600 boundary" \
    || { echo "FAIL: missing harness message"; failures=$((failures + 1)); }

run_gate one-built 0 "" gzip
check "one built package exits 0" 0 $?
[ "$(grep -vx ncurses "$tmp_evidence/one-built.calls" | wc -l)" -eq 1 ] \
    && [ "$(grep -vx ncurses "$tmp_evidence/one-built.calls")" = "gzip" ] \
    && echo "PASS: exactly one single-package lane build invocation" \
    || { echo "FAIL: one-package invocation"; failures=$((failures + 1)); }
[ "$(grep -cx ncurses "$tmp_evidence/one-built.calls")" -eq 1 ] \
    && echo "PASS: declared dependency built once" \
    || { echo "FAIL: dependency invocation count"; failures=$((failures + 1)); }

run_gate one-failed 0 psmisc psmisc
check "one failed package exits 1" 1 $?
grep -q '^psmisc	failed	exit=0$' "$tmp_evidence/one-failed.log" \
    && echo "PASS: failed package row is printed, not hidden" \
    || { echo "FAIL: failed package row"; failures=$((failures + 1)); }

run_gate unknown-package 0 "" not-a-package
check "unknown package fails closed" 2 $?

run_gate toybox-no-binary 0 "" toybox 1
check "a toybox status without its binary exits 1" 1 $?
grep -q '^toybox	missing-binary	exit=0$' "$tmp_evidence/toybox-no-binary.log" \
    && echo "PASS: missing toybox binary is a red row" \
    || { echo "FAIL: missing toybox binary row"; failures=$((failures + 1)); }

run_gate default-order
check "five built packages exit 0" 0 $?
[ "$(grep -vx ncurses "$tmp_evidence/default-order.calls" | wc -l)" -eq 5 ] \
    && [ "$(grep -vx ncurses "$tmp_evidence/default-order.calls" | tr '\n' ' ')" = "$lane_packages " ] \
    && echo "PASS: five separate single-package builds in lane order" \
    || { echo "FAIL: default order or invocation count"; failures=$((failures + 1)); }

rm -rf "$tmp/ravenbsd-packages/mksh"
run_gate missing-metadata
check "missing package metadata fails closed" 2 $?

echo "K642 gate self-test: $failures failure(s)"
[ "$failures" -eq 0 ] || exit 1
