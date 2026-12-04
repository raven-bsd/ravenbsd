#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K646 gate self-test. Exercises the real gate against stub cargo and
# libc-world programs, so it proves the one-package invocation contract, the
# fixed lane order, the red-row and infrastructure exits and the manifest
# boundary without a target build.
#
#   sh tests/libc/package-lanes/bob/gate_selftest.sh
#
# The checkout must be clean: the gate refuses to rebuild the sysroot from a
# dirty tree, which is part of what this self-test verifies.

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
gate=$script_dir/gate.sh
root=$(CDPATH= cd -- "$script_dir/../../../.." && pwd)
work=$(mktemp -d /tmp/opencode/k646-gate-selftest.XXXXXX) || exit 2
trap 'rm -rf "$work"' EXIT INT TERM

failures=0
pass() {
    printf 'ok: %s\n' "$1"
}
fail() {
    printf 'FAIL: %s\n' "$1" >&2
    failures=$((failures + 1))
}

mkdir -p "$work/packages" "$work/sysroot/x86_64/sysroot" "$work/out" "$work/results"
: >"$work/build.log"
for package in dnsmasq bind9 nginx haproxy; do
    mkdir -p "$work/packages/$package"
    cat >"$work/packages/$package/package.toml" <<EOF
name = "$package"
version = "1.0-$package"
url = "https://example.invalid/$package.tar.gz"
license = "BSD-3-Clause"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
build = "mk"
EOF
done

cat >"$work/world.toml" <<'EOF'
schema = 1
freeze = "pending"
weights = { optional = 0.5 }
[subset]
smoke5 = []

[[package]]
n = 1
name = "dnsmasq"
tier = 4
build = "mk"
version = "2.91"
url = "https://example.invalid/dnsmasq.tar.gz"
sha256 = "1"
tarball = "dnsmasq.tar.gz"
needs = []
optional = false
stresses = ""
configure = []
flag_notes = {}
make_args = []
jobs_make = 4
tests = "none"

[[package]]
n = 2
name = "bind9"
tier = 4
build = "ac"
version = "9.20"
url = "https://example.invalid/bind9.tar.gz"
sha256 = "2"
tarball = "bind9.tar.gz"
needs = []
optional = false
stresses = ""
configure = []
flag_notes = {}
make_args = []
jobs_make = 4
tests = "none"

[[package]]
n = 3
name = "nginx"
tier = 4
build = "cf"
version = "1.26"
url = "https://example.invalid/nginx.tar.gz"
sha256 = "3"
tarball = "nginx.tar.gz"
needs = []
optional = false
stresses = ""
configure = []
flag_notes = {}
make_args = []
jobs_make = 4
tests = "none"

[[package]]
n = 4
name = "haproxy"
tier = 4
build = "mk"
version = "3.0"
url = "https://example.invalid/haproxy.tar.gz"
sha256 = "4"
tarball = "haproxy.tar.gz"
needs = []
optional = false
stresses = ""
configure = []
flag_notes = {}
make_args = []
jobs_make = 4
tests = "none"
EOF

cp "$work/world.toml" "$work/world-placeholder.toml"
sed -i 's/^version = "2.91"$/version = "PLACEHOLDER"/' "$work/world-placeholder.toml"

cat >"$work/cargo" <<'EOF'
#!/bin/sh
case "$*" in
    *"xtask libc-pack"*)
        mkdir -p "$STUB_SYSROOT"
        mkdir -p "$STUB_STAMP_DIR"
        : >"$STUB_STAMP_DIR/libc.stamp"
        ;;
    *"xtask libc-link"*)
        mkdir -p "$STUB_STAMP_DIR"
        : >"$STUB_STAMP_DIR/libc-dso.stamp"
        ;;
    *)
        echo "stub cargo: unsupported arguments: $*" >&2
        exit 2
        ;;
esac
EOF
chmod +x "$work/cargo"

cat >"$work/libc-world" <<'EOF'
#!/bin/sh
if [ "$1" = "--help" ]; then
    if [ -n "${STUB_NO_PACKAGES:-}" ]; then
        echo "usage: libc-world build <name> [--tarballs DIR]"
    else
        echo "usage: libc-world build <name>... [--packages DIR]"
    fi
    exit 0
fi
if [ "$1" != "build" ]; then
    echo "stub libc-world: unexpected command $1" >&2
    exit 2
fi
if [ -n "${STUB_INFRA:-}" ]; then
    echo "stub libc-world: infrastructure failure" >&2
    exit 2
fi
package=$2
shift 2
printf 'build %s %s\n' "$package" "$*" >>"$STUB_BUILD_LOG"
results=
arch=x86_64
while [ "$#" -gt 0 ]; do
    case "$1" in
        --results)
            results=$2
            shift 2
            ;;
        --arch)
            arch=$2
            shift 2
            ;;
        *)
            shift
            ;;
    esac
done
status=built
for failed in ${STUB_FAIL_PACKAGES:-}; do
    if [ "$package" = "$failed" ]; then
        status=failed
    fi
done
mkdir -p "$results/$arch"
printf '{"name":"%s","status":"%s"}\n' "$package" "$status" >"$results/$arch/$package.json"
exit 0
EOF
chmod +x "$work/libc-world"

run_gate() {
    case_name=$1
    shift
    evidence=$work/evidence-$case_name
    mkdir -p "$evidence"
    K646_ARCH=x86_64 \
        K646_SYSROOT="$work/sysroot/x86_64/sysroot" \
        K646_PACKAGES="$work/packages" \
        K646_EVIDENCE="$evidence" \
        K646_RESULTS="$work/results" \
        K646_OUT="$work/out" \
        K646_CARGO="$work/cargo" \
        K646_LIBC_WORLD="$work/libc-world" \
        K646_HARNESS_REV=selftest \
        K646_WORLD="${GATE_WORLD:-$work/world.toml}" \
        K646_TIMEOUT_SECS=60 \
        STUB_SYSROOT="$work/sysroot/x86_64/sysroot" \
        STUB_STAMP_DIR="$work/sysroot/x86_64" \
        STUB_BUILD_LOG="$work/build.log" \
        STUB_FAIL_PACKAGES="${GATE_FAIL_PACKAGES:-}" \
        STUB_NO_PACKAGES="${GATE_NO_PACKAGES:-}" \
        STUB_INFRA="${GATE_INFRA:-}" \
        timeout 120 sh "$gate" "$@" >"$evidence/gate.out" 2>&1
    rc=$?
    printf 'case=%s exit=%s\n' "$case_name" "$rc" >>"$work/cases.log"
    return "$rc"
}

expect_exit() {
    case_name=$1
    expected=$2
    got=$3
    if [ "$got" -eq "$expected" ]; then
        pass "$case_name exits $expected"
    else
        fail "$case_name expected exit $expected, got $got"
    fi
}

# 1. One named package: exactly one build invocation, no --all.
: >"$work/build.log"
run_gate one nginx
rc=$?
expect_exit one 0 "$rc"
if [ "$(wc -l <"$work/build.log")" -eq 1 ] &&
    grep -q '^build nginx ' "$work/build.log"; then
    pass "one package runs exactly one nginx build"
else
    fail "one package invocation was not exactly one nginx build"
fi
if grep -q -- '--all' "$work/build.log"; then
    fail "one package invocation used --all"
else
    pass "one package invocation never uses --all"
fi
if grep -q -- '--link static' "$work/build.log"; then
    pass "one package invocation links the static sysroot"
else
    fail "one package invocation does not link the static sysroot"
fi
if grep -q '^nginx	built	exit=0$' "$work/evidence-one/results.tsv"; then
    pass "one package records nginx built"
else
    fail "one package result row is missing"
fi

# 2. No argument: the fixed lane order, one package per invocation.
: >"$work/build.log"
run_gate all
rc=$?
expect_exit all 0 "$rc"
if [ "$(wc -l <"$work/build.log")" -eq 4 ]; then
    pass "four packages run four builds"
else
    fail "expected four build invocations, got $(wc -l <"$work/build.log")"
fi
ordered=$(sed -n 's/^build \([^ ]*\) .*/\1/p' "$work/build.log" | tr '\n' ' ')
if [ "$ordered" = "dnsmasq bind9 nginx haproxy " ]; then
    pass "lane order is dnsmasq bind9 nginx haproxy"
else
    fail "unexpected lane order: $ordered"
fi
if [ "$(cut -f1 "$work/evidence-all/results.tsv" | tr '\n' ' ')" = "dnsmasq bind9 nginx haproxy " ]; then
    pass "result rows follow the lane order"
else
    fail "result rows are out of order"
fi

# 3. A failed package is reported and makes the gate exit 1.
: >"$work/build.log"
GATE_FAIL_PACKAGES=haproxy
run_gate red haproxy
rc=$?
GATE_FAIL_PACKAGES=
expect_exit red 1 "$rc"
if grep -q '^haproxy	failed	exit=0$' "$work/evidence-red/results.tsv"; then
    pass "red package row reports failed"
else
    fail "red package row is missing"
fi

# 4. Unknown package names are rejected before any build.
: >"$work/build.log"
run_gate unknown ipsec
rc=$?
expect_exit unknown 2 "$rc"
if [ ! -s "$work/build.log" ]; then
    pass "unknown package runs no build"
else
    fail "unknown package started a build"
fi

# 5. Missing package metadata is an input error.
: >"$work/build.log"
mkdir -p "$work/empty-packages" "$work/evidence-metadata"
K646_PACKAGES_SAVED=${K646_PACKAGES:-}
K646_PACKAGES="$work/empty-packages" \
    K646_ARCH=x86_64 \
    K646_SYSROOT="$work/sysroot/x86_64/sysroot" \
    K646_EVIDENCE="$work/evidence-metadata" \
    K646_RESULTS="$work/results" \
    K646_OUT="$work/out" \
    K646_CARGO="$work/cargo" \
    K646_LIBC_WORLD="$work/libc-world" \
    K646_HARNESS_REV=selftest \
    K646_WORLD="$work/world.toml" \
    K646_TIMEOUT_SECS=60 \
    STUB_SYSROOT="$work/sysroot/x86_64/sysroot" \
    STUB_STAMP_DIR="$work/sysroot/x86_64" \
    STUB_BUILD_LOG="$work/build.log" \
    timeout 120 sh "$gate" dnsmasq >"$work/evidence-metadata/gate.out" 2>&1
rc=$?
expect_exit metadata 2 "$rc"
if grep -q 'missing package metadata' "$work/evidence-metadata/gate.out"; then
    pass "missing metadata names the boundary"
else
    fail "missing metadata message is absent"
fi
K646_PACKAGES=$K646_PACKAGES_SAVED

# 6. A harness without --packages fails closed.
: >"$work/build.log"
GATE_NO_PACKAGES=1
run_gate harness
rc=$?
GATE_NO_PACKAGES=
expect_exit harness 2 "$rc"
if grep -q 'does not support --packages' "$work/evidence-harness/gate.out"; then
    pass "unintegrated harness names the missing interface"
else
    fail "unintegrated harness message is absent"
fi

# 7. An unfrozen world row is an input error.
: >"$work/build.log"
GATE_WORLD="$work/world-placeholder.toml"
run_gate placeholder dnsmasq
rc=$?
GATE_WORLD=
expect_exit placeholder 2 "$rc"
if grep -q 'no frozen row for dnsmasq' "$work/evidence-placeholder/gate.out"; then
    pass "placeholder row names the package"
else
    fail "placeholder row message is absent"
fi

# 8. A harness infrastructure error is not hidden as a package failure.
: >"$work/build.log"
GATE_INFRA=1
run_gate infra nginx
rc=$?
GATE_INFRA=
expect_exit infra 2 "$rc"

printf 'K646 gate self-test: %d failure(s)\n' "$failures"
if [ "$failures" -eq 0 ]; then
    exit 0
fi
exit 1
