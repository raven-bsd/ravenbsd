#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Self-test for the K647 single-package lane gate. It uses a stub cargo command
# so the gate contract is exercised without building the four real packages:
#
#   * a checkout without the K600 `--packages` interface fails closed (exit 2);
#   * one built package exits 0 and invokes exactly one single-package build;
#   * one failed package exits 1 and prints the red row;
#   * an unknown package name fails closed (exit 2);
#   * the default order invokes four separate single-package builds;
#   * missing package metadata fails closed (exit 2).
#
# The stub only imitates the external cargo/libc-world interface; the gate
# logic, exit codes and result parsing under test are the real gate.sh.

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
gate=$script_dir/gate.sh
tmp=$(mktemp -d "${TMPDIR:-/tmp}/k647-selftest.XXXXXX") || exit 2
tmp_evidence=$(mktemp -d "${TMPDIR:-/tmp}/k647-selftest-evidence.XXXXXX") || exit 2
trap 'rm -rf "$tmp" "$tmp_evidence"' EXIT INT TERM

lane_packages="rsync python3 perl luajit"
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
mkdir -p "$tmp/tests/libc/package-lanes/jerry" \
    "$tmp/build/x86_64/sysroot" \
    "$tmp/libc/ravenlibc" \
    "$tmp/ravenbsd-packages" \
    "$tmp/bin"
cp "$gate" "$tmp/tests/libc/package-lanes/jerry/gate.sh" || exit 2
: >"$tmp/libc/ravenlibc/world.toml"
: >"$tmp/build/x86_64/libc.stamp"
: >"$tmp/build/x86_64/libc-dso.stamp"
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
git -C "$tmp" -c user.name=K647 -c user.email=k647@invalid add -A || exit 2
git -C "$tmp" -c user.name=K647 -c user.email=k647@invalid commit -qm fixture || exit 2

cat >"$tmp/bin/cargo" <<'EOF'
#!/bin/sh
for arg in "$@"; do
    case $arg in
        --help)
            if [ "${K647_STUB_NO_PACKAGES:-0}" = 1 ]; then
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
            if [ -n "${K647_STUB_LOG:-}" ]; then
                printf '%s\n' "$package" >>"$K647_STUB_LOG"
            fi
            mkdir -p "$results/$arch"
            if [ "${K647_STUB_FAIL_PACKAGE:-}" = "$package" ]; then
                printf '{"name": "%s", "status": "failed"}\n' "$package" >"$results/$arch/$package.json"
            else
                printf '{"name": "%s", "status": "built"}\n' "$package" >"$results/$arch/$package.json"
            fi
            exit 0
            ;;
    esac
done
exit 0
EOF
chmod +x "$tmp/bin/cargo"

cat >"$tmp/bin/build-python" <<'EOF'
#!/bin/sh
[ -n "${K647_STUB_PY_LOG:-}" ] && printf 'invoked\n' >>"$K647_STUB_PY_LOG"
printf '%s\n' "$K647_STUB_PY_PATH"
EOF
chmod +x "$tmp/bin/build-python"
git -C "$tmp" -c user.name=K647 -c user.email=k647@invalid add -A || exit 2
git -C "$tmp" -c user.name=K647 -c user.email=k647@invalid commit -qm fixture-stub || exit 2

run_gate() {
    label=$1
    no_packages=${2:-0}
    fail_package=${3:-}
    package_arg=${4:-}
    evidence=$tmp_evidence/$label
    : >"$tmp_evidence/$label.calls"
    env PATH=$tmp/bin:$PATH \
        K647_ARCH=x86_64 \
        K647_SYSROOT=$tmp/build/x86_64/sysroot \
        K647_PACKAGES=$tmp/ravenbsd-packages \
        K647_EVIDENCE=$evidence \
        K647_RESULTS=$evidence/results \
        K647_OUT=$tmp_evidence/out-$label \
        K647_CARGO=$tmp/bin/cargo \
        K647_BUILD_PYTHON=$tmp/bin/build-python \
        K647_STUB_PY_LOG=$tmp_evidence/$label.python \
        K647_STUB_PY_PATH=$tmp/bin \
        K647_STUB_NO_PACKAGES=$no_packages \
        K647_STUB_FAIL_PACKAGE=$fail_package \
        K647_STUB_LOG=$tmp_evidence/$label.calls \
        sh "$tmp/tests/libc/package-lanes/jerry/gate.sh" $package_arg \
        >"$tmp_evidence/$label.log" 2>&1
}

run_gate no-harness 1
check "missing --packages fails closed" 2 $?
grep -q "K600 harness is not integrated" "$tmp_evidence/no-harness.log" \
    && echo "PASS: missing harness names the K600 boundary" \
    || { echo "FAIL: missing harness message"; failures=$((failures + 1)); }

run_gate one-built 0 "" python3
check "one built package exits 0" 0 $?
[ "$(wc -l <"$tmp_evidence/one-built.calls")" -eq 1 ] \
    && [ "$(cat "$tmp_evidence/one-built.calls")" = "python3" ] \
    && echo "PASS: exactly one single-package build invocation" \
    || { echo "FAIL: one-package invocation"; failures=$((failures + 1)); }
if [ -f "$tmp_evidence/one-built.python" ] \
    && [ "$(wc -l <"$tmp_evidence/one-built.python")" -eq 1 ]; then
    echo "PASS: build python staged for python3"
else
    echo "FAIL: build python staged for python3"
    failures=$((failures + 1))
fi

run_gate one-failed 0 rsync rsync
check "one failed package exits 1" 1 $?
grep -q '^rsync	failed	exit=0$' "$tmp_evidence/one-failed.log" \
    && echo "PASS: failed package row is printed, not hidden" \
    || { echo "FAIL: failed package row"; failures=$((failures + 1)); }
if [ ! -f "$tmp_evidence/one-failed.python" ]; then
    echo "PASS: build python staged only for python3"
else
    echo "FAIL: build python staged for a non-python3 package"
    failures=$((failures + 1))
fi

run_gate unknown-package 0 "" not-a-package
check "unknown package fails closed" 2 $?

run_gate default-order
check "four built packages exit 0" 0 $?
[ "$(wc -l <"$tmp_evidence/default-order.calls")" -eq 4 ] \
    && [ "$(tr '\n' ' ' <"$tmp_evidence/default-order.calls")" = "$lane_packages " ] \
    && echo "PASS: four separate single-package builds in lane order" \
    || { echo "FAIL: default order or invocation count"; failures=$((failures + 1)); }

rm -rf "$tmp/ravenbsd-packages/perl"
run_gate missing-metadata
check "missing package metadata fails closed" 2 $?

echo "K647 gate self-test: $failures failure(s)"
[ "$failures" -eq 0 ] || exit 1
