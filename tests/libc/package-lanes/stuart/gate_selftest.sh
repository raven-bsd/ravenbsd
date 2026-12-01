#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Self-test for the K650 single-package lane gate. It uses a stub cargo command
# so the gate contract is exercised without building the real packages:
#
#   * a checkout without the K600 `--packages` interface fails closed (exit 2);
#   * no package argument builds the four lane packages in order (exit 0);
#   * more than one package argument fails closed (exit 2);
#   * one built package exits 0 and invokes exactly one single-package build;
#   * one failed package exits 1 and prints the red row;
#   * a strong undefined symbol fails the build contract (exit 1);
#   * a libc patch fails the build contract (exit 1);
#   * weak undefined symbols pass the build contract (exit 0);
#   * an unknown package name fails closed (exit 2);
#   * the libedit `needs = ["ncurses"]` prefix is staged, never rebuilt;
#   * a missing dependency prefix fails closed (exit 2);
#   * missing package metadata fails closed (exit 2).
#
# The stub only imitates the external cargo/libc-world interface; the gate
# logic, exit codes and result parsing under test are the real gate.sh.

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
gate=$script_dir/gate.sh
tmp=$(mktemp -d "${TMPDIR:-/tmp}/k650-selftest.XXXXXX") || exit 2
tmp_evidence=$(mktemp -d "${TMPDIR:-/tmp}/k650-selftest-evidence.XXXXXX") || exit 2
trap 'rm -rf "$tmp" "$tmp_evidence"' EXIT INT TERM

lane_packages="libedit libxml2 expat json-c"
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
mkdir -p "$tmp/tests/libc/package-lanes/stuart" \
    "$tmp/build/x86_64/sysroot" \
    "$tmp/libc/ravenlibc" \
    "$tmp/ravenbsd-packages" \
    "$tmp/deps/x86_64/ncurses/dest/usr/lib" \
    "$tmp/bin"
cp "$gate" "$tmp/tests/libc/package-lanes/stuart/gate.sh" || exit 2
cat >"$tmp/libc/ravenlibc/world.toml" <<'EOF'
[[package]]
name = "libedit"
needs = ["ncurses"]

[[package]]
name = "libxml2"
needs = []

[[package]]
name = "expat"
needs = []

[[package]]
name = "json-c"
needs = []
EOF
: >"$tmp/build/x86_64/libc.stamp"
: >"$tmp/build/x86_64/libc-dso.stamp"
: >"$tmp/deps/x86_64/ncurses/dest/usr/lib/libncurses.a"
: >"$tmp/bin/ld.lld"
chmod +x "$tmp/bin/ld.lld"
for package in $lane_packages; do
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
git -C "$tmp" -c user.name=K650 -c user.email=k650@invalid add -A || exit 2
git -C "$tmp" -c user.name=K650 -c user.email=k650@invalid commit -qm fixture || exit 2

cat >"$tmp/bin/cargo" <<'EOF'
#!/bin/sh
for arg in "$@"; do
    case $arg in
        --help)
            if [ "${K650_STUB_NO_PACKAGES:-0}" = 1 ]; then
                echo "libc-world build [--tarballs DIR]"
            else
                echo "libc-world build [--packages DIR]"
            fi
            exit 0
            ;;
        xtask)
            exit 0
            ;;
        build)
            package=
            results=
            arch=
            previous=
            for value in "$@"; do
                case $previous in
                    --results) results=$value ;;
                    --arch) arch=$value ;;
                esac
                if [ "$previous" = build ]; then
                    package=$value
                fi
                previous=$value
            done
            if [ -n "${K650_STUB_LOG:-}" ]; then
                printf '%s\n' "$package" >>"$K650_STUB_LOG"
            fi
            mkdir -p "$results/$arch/undef"
            if [ "${K650_STUB_FAIL_PACKAGE:-}" = "$package" ]; then
                printf '{"name": "%s", "status": "failed", "libc_patches": 0, "libc_probe_failed": []}\n' "$package" >"$results/$arch/$package.json"
            else
                printf '{"name": "%s", "status": "built", "libc_patches": %s, "libc_probe_failed": []}\n' "$package" "${K650_STUB_PATCHES:-0}" >"$results/$arch/$package.json"
                if [ -n "${K650_STUB_UNDEF:-}" ]; then
                    printf '%s\n' "$K650_STUB_UNDEF" | tr ' ' '\n' | sed '/^$/d' | tr ':' '\t' >"$results/$arch/undef/$package.undef"
                fi
            fi
            exit 0
            ;;
    esac
done
exit 0
EOF
chmod +x "$tmp/bin/cargo"
git -C "$tmp" -c user.name=K650 -c user.email=k650@invalid add -A || exit 2
git -C "$tmp" -c user.name=K650 -c user.email=k650@invalid commit -qm fixture-stub || exit 2

run_gate() {
    label=$1
    no_packages=${2:-0}
    fail_package=${3:-}
    package_arg=${4:-}
    dep_build=${5:-$tmp/deps}
    evidence=$tmp_evidence/$label
    : >"$tmp_evidence/$label.calls"
    env PATH=$tmp/bin:$PATH \
        K650_ARCH=x86_64 \
        K650_SYSROOT=$tmp/build/x86_64/sysroot \
        K650_PACKAGES=$tmp/ravenbsd-packages \
        K650_DEP_BUILD=$dep_build \
        K650_EVIDENCE=$evidence \
        K650_RESULTS=$evidence/results \
        K650_OUT=$tmp_evidence/out-$label \
        K650_CARGO=$tmp/bin/cargo \
        K650_STUB_NO_PACKAGES=$no_packages \
        K650_STUB_FAIL_PACKAGE=$fail_package \
        K650_STUB_UNDEF="${K650_STUB_UNDEF:-}" \
        K650_STUB_PATCHES=${K650_STUB_PATCHES:-0} \
        K650_STUB_LOG=$tmp_evidence/$label.calls \
        sh "$tmp/tests/libc/package-lanes/stuart/gate.sh" $package_arg \
        >"$tmp_evidence/$label.log" 2>&1
}

run_gate no-harness 1 "" json-c
check "missing --packages fails closed" 2 $?
grep -q "K600 harness is not integrated" "$tmp_evidence/no-harness.log" \
    && echo "PASS: missing harness names the K600 boundary" \
    || { echo "FAIL: missing harness message"; failures=$((failures + 1)); }

run_gate default-order
check "no package argument builds the lane in order" 0 $?
[ "$(wc -l <"$tmp_evidence/default-order.calls")" -eq 4 ] \
    && [ "$(tr '\n' ' ' <"$tmp_evidence/default-order.calls")" = "$lane_packages " ] \
    && echo "PASS: four separate single-package builds in lane order" \
    || { echo "FAIL: default order or invocation count"; failures=$((failures + 1)); }

run_gate multi-package 0 "" "libedit libxml2"
check "more than one package argument fails closed" 2 $?
[ ! -s "$tmp_evidence/multi-package.calls" ] \
    && echo "PASS: no build starts for a multi-package invocation" \
    || { echo "FAIL: multi-package invocation started a build"; failures=$((failures + 1)); }

run_gate one-built 0 "" json-c
check "one built package exits 0" 0 $?
[ "$(wc -l <"$tmp_evidence/one-built.calls")" -eq 1 ] \
    && [ "$(cat "$tmp_evidence/one-built.calls")" = "json-c" ] \
    && echo "PASS: exactly one single-package build invocation" \
    || { echo "FAIL: one-package invocation"; failures=$((failures + 1)); }

run_gate one-failed 0 libxml2 libxml2
check "one failed package exits 1" 1 $?
grep -q '^libxml2	failed	exit=0' "$tmp_evidence/one-failed.log" \
    && echo "PASS: failed package row is printed, not hidden" \
    || { echo "FAIL: failed package row"; failures=$((failures + 1)); }

K650_STUB_UNDEF='libedit_thunk:w _init:w'
run_gate weak-undefined 0 "" json-c
check "weak undefined symbols pass the build contract" 0 $?
grep -q 'strong_undef=0' "$tmp_evidence/weak-undefined/results.tsv" \
    && echo "PASS: weak undefined symbols are counted and allowed" \
    || { echo "FAIL: weak undefined accounting"; failures=$((failures + 1)); }
unset K650_STUB_UNDEF

K650_STUB_UNDEF='missing_helper:U'
run_gate strong-undefined 0 "" json-c
check "a strong undefined symbol fails the build contract" 1 $?
grep -q '^json-c	contract-failed	exit=0	libc_patches=0' "$tmp_evidence/strong-undefined.log" \
    && echo "PASS: strong undefined row is printed as contract-failed" \
    || { echo "FAIL: strong undefined contract row"; failures=$((failures + 1)); }
unset K650_STUB_UNDEF

K650_STUB_PATCHES=1
run_gate libc-patch 0 "" json-c
check "a libc patch fails the build contract" 1 $?
unset K650_STUB_PATCHES

run_gate unknown-package 0 "" not-a-package
check "unknown package fails closed" 2 $?

run_gate dependency-staged 0 "" libedit
check "dependency package builds" 0 $?
grep -q "^libedit	ncurses	" "$tmp_evidence/dependency-staged/dependencies.tsv" \
    && [ -f "$tmp_evidence/out-dependency-staged/x86_64/ncurses/dest/usr/lib/libncurses.a" ] \
    && echo "PASS: dependency prefix is staged, not rebuilt" \
    || { echo "FAIL: dependency staging"; failures=$((failures + 1)); }
[ "$(wc -l <"$tmp_evidence/dependency-staged.calls")" -eq 1 ] \
    && [ "$(cat "$tmp_evidence/dependency-staged.calls")" = "libedit" ] \
    && echo "PASS: dependency staging does not rebuild the dependency" \
    || { echo "FAIL: dependency rebuild"; failures=$((failures + 1)); }

run_gate missing-dependency 0 "" libedit "$tmp/no-such-build-tree"
check "missing dependency prefix fails closed" 2 $?

rm -rf "$tmp/ravenbsd-packages/json-c"
run_gate missing-metadata 0 "" json-c
check "missing package metadata fails closed" 2 $?

echo "K650 gate self-test: $failures failure(s)"
[ "$failures" -eq 0 ] || exit 1
