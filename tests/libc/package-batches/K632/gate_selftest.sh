#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Self-test for the K632 acceptance gate. It uses a stub cargo command so the
# gate's contract can be exercised without building the ten real packages:
#
#   * a checkout without the K600 `--packages` interface fails closed (exit 2);
#   * ten `built` results exit 0 and print one line per package;
#   * the K600 static link mode is passed to every package build;
#   * declared needs are staged before the package that needs them;
#   * one non-built result exits 1 (mutation: the red row is not hidden);
#   * missing package metadata fails closed (exit 2).
#
# The stub only imitates the external `cargo`/`libc-world` interface; the gate
# logic, exit codes and result parsing under test are the real gate.sh.

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
gate=$script_dir/gate.sh
tmp=$(mktemp -d "${TMPDIR:-/tmp}/k632-selftest.XXXXXX") || exit 2
tmp_evidence=$(mktemp -d "${TMPDIR:-/tmp}/k632-selftest-evidence.XXXXXX") || exit 2
trap 'rm -rf "$tmp" "$tmp_evidence"' EXIT INT TERM

packages="nginx haproxy mosquitto rsync python3 perl luajit ruby php-cli rustc-cargo"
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
mkdir -p "$tmp/tests/libc/package-batches/K632" \
    "$tmp/build/x86_64/sysroot" \
    "$tmp/libc/ravenlibc" \
    "$tmp/ravenbsd-packages" \
    "$tmp/bin"
cp "$gate" "$tmp/tests/libc/package-batches/K632/gate.sh" || exit 2
: >"$tmp/libc/ravenlibc/world.toml"
: >"$tmp/build/x86_64/libc.stamp"
: >"$tmp/build/x86_64/libc-dso.stamp"
: >"$tmp/bin/ld.lld"
chmod +x "$tmp/bin/ld.lld"
for package in $packages; do
    mkdir -p "$tmp/ravenbsd-packages/$package"
    cat >"$tmp/ravenbsd-packages/$package/package.toml" <<EOF
[package]
name = "$package"
version = "1.0"
url = "https://example.invalid/$package.tar.gz"
license = "BSD-3-Clause"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
build = "ac"
EOF
done
git -C "$tmp" init -q || exit 2
git -C "$tmp" -c user.name=K632 -c user.email=k632@invalid add -A || exit 2
git -C "$tmp" -c user.name=K632 -c user.email=k632@invalid commit -qm fixture || exit 2

cat >"$tmp/bin/cargo" <<'EOF'
#!/bin/sh
for arg in "$@"; do
    case $arg in
        --help)
            if [ "${K632_STUB_NO_PACKAGES:-0}" = 1 ]; then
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
            mkdir -p "$results/$arch"
            if [ "${K632_STUB_FAIL_PACKAGE:-}" = "$package" ]; then
                printf '{"name": "%s", "status": "failed"}\n' "$package" >"$results/$arch/$package.json"
            else
                printf '{"name": "%s", "status": "built"}\n' "$package" >"$results/$arch/$package.json"
                mkdir -p "${K632_STUB_OUT:?}/$arch/$package/dest"
            fi
            exit 0
            ;;
    esac
done
exit 0
EOF
chmod +x "$tmp/bin/cargo"
git -C "$tmp" -c user.name=K632 -c user.email=k632@invalid add -A || exit 2
git -C "$tmp" -c user.name=K632 -c user.email=k632@invalid commit -qm fixture-stub || exit 2

run_gate() {
    label=$1
    no_packages=${2:-0}
    fail_package=${3:-}
    evidence=$tmp_evidence/$label
    env PATH=$tmp/bin:$PATH \
        K632_ARCH=x86_64 \
        K632_SYSROOT=$tmp/build/x86_64/sysroot \
        K632_PACKAGES=$tmp/ravenbsd-packages \
        K632_EVIDENCE=$evidence \
        K632_RESULTS=$evidence/results \
        K632_OUT=$tmp_evidence/out-$label \
        K632_CARGO=$tmp/bin/cargo \
        K632_WORLD=$tmp/libc/ravenlibc/world.toml \
        K632_STUB_NO_PACKAGES=$no_packages \
        K632_STUB_FAIL_PACKAGE=$fail_package \
        K632_STUB_OUT=$tmp_evidence/out-$label \
        sh "$tmp/tests/libc/package-batches/K632/gate.sh" >"$tmp_evidence/$label.log" 2>&1
}

run_gate no-harness 1
check "missing --packages fails closed" 2 $?
grep -q "K600 harness is not integrated" "$tmp_evidence/no-harness.log" \
    && echo "PASS: missing harness names the K600 boundary" \
    || { echo "FAIL: missing harness message"; failures=$((failures + 1)); }

run_gate green-all
check "ten built packages exit 0" 0 $?
[ "$(grep -c '	built	exit=0$' "$tmp_evidence/green-all.log")" -eq 10 ] \
    && echo "PASS: ten per-package result lines" \
    || { echo "FAIL: per-package result lines"; failures=$((failures + 1)); }
[ "$(grep -c -- '--link static' "$tmp_evidence/green-all/commands.log")" -eq 10 ] \
    && echo "PASS: the K600 static link mode is passed to every build" \
    || { echo "FAIL: link mode"; failures=$((failures + 1)); }

# Dependency staging: nginx needs zlib, so the zlib invocation must come first.
cat >"$tmp/libc/ravenlibc/world.toml" <<'EOF'
[[package]]
name = "nginx"
needs = ["zlib"]

[[package]]
name = "zlib"
needs = []
EOF
mkdir -p "$tmp/ravenbsd-packages/zlib"
cat >"$tmp/ravenbsd-packages/zlib/package.toml" <<'EOF'
[package]
name = "zlib"
version = "1.0"
url = "https://example.invalid/zlib.tar.gz"
license = "Zlib"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
build = "ac"
EOF
git -C "$tmp" -c user.name=K632 -c user.email=k632@invalid add -A || exit 2
git -C "$tmp" -c user.name=K632 -c user.email=k632@invalid commit -qm fixture-needs || exit 2
run_gate dep-stage
check "dependency staging exits 0" 0 $?
first_invocation=$(grep -m 1 ' build ' "$tmp_evidence/dep-stage/commands.log")
case $first_invocation in
    *" build zlib "*) echo "PASS: declared need is staged before the package" ;;
    *) echo "FAIL: dependency staging order"; failures=$((failures + 1)) ;;
esac

# Restore the empty world for the red case.
: >"$tmp/libc/ravenlibc/world.toml"
git -C "$tmp" -c user.name=K632 -c user.email=k632@invalid add -A || exit 2
git -C "$tmp" -c user.name=K632 -c user.email=k632@invalid commit -qm fixture-clear || exit 2
run_gate red-ruby 0 ruby
check "one failed package exits 1" 1 $?
grep -q '^ruby	failed	exit=0$' "$tmp_evidence/red-ruby.log" \
    && echo "PASS: failed package row is printed, not hidden" \
    || { echo "FAIL: failed package row"; failures=$((failures + 1)); }

rm -rf "$tmp/ravenbsd-packages/perl"
git -C "$tmp" -c user.name=K632 -c user.email=k632@invalid add -A || exit 2
git -C "$tmp" -c user.name=K632 -c user.email=k632@invalid commit -qm fixture-missing || exit 2
run_gate missing-metadata
check "missing package metadata fails closed" 2 $?

echo "K632 gate self-test: $failures failure(s)"
[ "$failures" -eq 0 ] || exit 1
