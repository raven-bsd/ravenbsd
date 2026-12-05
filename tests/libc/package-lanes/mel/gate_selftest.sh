#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Self-test for the K648 single-package lane gate. It uses a stub cargo command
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
tmp=$(mktemp -d "${TMPDIR:-/tmp}/k648-selftest.XXXXXX") || exit 2
tmp_evidence=$(mktemp -d "${TMPDIR:-/tmp}/k648-selftest-evidence.XXXXXX") || exit 2
trap 'rm -rf "$tmp" "$tmp_evidence"' EXIT INT TERM

lane_packages="ruby php-cli rustc-cargo llvm"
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
mkdir -p "$tmp/tests/libc/package-lanes/mel" \
    "$tmp/tests/libc/package-lanes/steve" \
    "$tmp/build/x86_64/sysroot" \
    "$tmp/libc/ravenlibc" \
    "$tmp/ravenbsd-packages" \
    "$tmp/host-llvm/bin" \
    "$tmp/bin"
cp "$gate" "$tmp/tests/libc/package-lanes/mel/gate.sh" || exit 2
cat >"$tmp/tests/libc/package-lanes/steve/build-llvm.sh" <<'EOF'
#!/bin/sh
if [ -n "${K648_STUB_HOST_LLVM_LOG:-}" ]; then
    printf 'called\n' >>"$K648_STUB_HOST_LLVM_LOG"
fi
printf '%s\n' "$(CDPATH= cd -- "$(dirname -- "$0")/../../../../host-llvm/bin" && pwd)"
EOF
chmod +x "$tmp/tests/libc/package-lanes/steve/build-llvm.sh"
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
git -C "$tmp" -c user.name=K648 -c user.email=k648@invalid add -A || exit 2
git -C "$tmp" -c user.name=K648 -c user.email=k648@invalid commit -qm fixture || exit 2

cat >"$tmp/bin/cargo" <<'EOF'
#!/bin/sh
for arg in "$@"; do
    case $arg in
        --help)
            if [ "${K648_STUB_NO_PACKAGES:-0}" = 1 ]; then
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
            link=
            timeout_secs=
            previous=
            for value in "$@"; do
                case $previous in
                    --results) results=$value ;;
                    --arch) arch=$value ;;
                    --link) link=$value ;;
                    --timeout-secs) timeout_secs=$value ;;
                esac
                if [ "$previous" = build ]; then
                    package=$value
                fi
                previous=$value
            done
            if [ -n "${K648_STUB_LOG:-}" ]; then
                printf '%s\n' "$package" >>"$K648_STUB_LOG"
            fi
            if [ -n "${K648_STUB_LINK_LOG:-}" ]; then
                printf '%s\n' "$link" >>"$K648_STUB_LINK_LOG"
            fi
            if [ -n "${K648_STUB_TIMEOUT_LOG:-}" ]; then
                printf '%s\n' "$timeout_secs" >>"$K648_STUB_TIMEOUT_LOG"
            fi
            if [ -n "${K648_STUB_LLVM_LOG:-}" ]; then
                printf '%s|%s\n' "${LLVM_CONFIG:-}" "${LLVM_NATIVE_TOOL_DIR:-}" >>"$K648_STUB_LLVM_LOG"
            fi
            if [ -n "${K648_STUB_HOST_TOOL_LOG:-}" ]; then
                printf '%s|%s\n' "$(printenv 'CXX_x86_64_unknown_linux_gnu')" "$(printenv 'CC_x86_64_unknown_linux_gnu')" >>"$K648_STUB_HOST_TOOL_LOG"
            fi
            mkdir -p "$results/$arch"
            if [ "${K648_STUB_FAIL_PACKAGE:-}" = "$package" ]; then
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
git -C "$tmp" -c user.name=K648 -c user.email=k648@invalid add -A || exit 2
git -C "$tmp" -c user.name=K648 -c user.email=k648@invalid commit -qm fixture-stub || exit 2

run_gate() {
    label=$1
    no_packages=${2:-0}
    fail_package=${3:-}
    package_arg=${4:-}
    step_timeout=${5:-}
    evidence=$tmp_evidence/$label
    : >"$tmp_evidence/$label.calls"
    env PATH=$tmp/bin:$PATH \
        K648_ARCH=x86_64 \
        K648_SYSROOT=$tmp/build/x86_64/sysroot \
        K648_PACKAGES=$tmp/ravenbsd-packages \
        K648_EVIDENCE=$evidence \
        K648_RESULTS=$evidence/results \
        K648_OUT=$tmp_evidence/out-$label \
        K648_CARGO=$tmp/bin/cargo \
        K648_STEP_TIMEOUT=$step_timeout \
        K648_STUB_NO_PACKAGES=$no_packages \
        K648_STUB_FAIL_PACKAGE=$fail_package \
        K648_STUB_LOG=$tmp_evidence/$label.calls \
        K648_STUB_LINK_LOG=$tmp_evidence/$label.link \
        K648_STUB_TIMEOUT_LOG=$tmp_evidence/$label.timeout \
        K648_STUB_LLVM_LOG=$tmp_evidence/$label.llvm \
        K648_STUB_HOST_TOOL_LOG=$tmp_evidence/$label.host-tools \
        K648_STUB_HOST_LLVM_LOG=$tmp_evidence/$label.host-llvm \
        sh "$tmp/tests/libc/package-lanes/mel/gate.sh" $package_arg \
        >"$tmp_evidence/$label.log" 2>&1
}

run_gate no-harness 1
check "missing --packages fails closed" 2 $?
grep -q "K600 harness is not integrated" "$tmp_evidence/no-harness.log" \
    && echo "PASS: missing harness names the K600 boundary" \
    || { echo "FAIL: missing harness message"; failures=$((failures + 1)); }

run_gate one-built 0 "" ruby
check "one built package exits 0" 0 $?
[ "$(wc -l <"$tmp_evidence/one-built.calls")" -eq 1 ] \
    && [ "$(cat "$tmp_evidence/one-built.calls")" = "ruby" ] \
    && echo "PASS: exactly one single-package build invocation" \
    || { echo "FAIL: one-package invocation"; failures=$((failures + 1)); }
[ "$(cat "$tmp_evidence/one-built.link" 2>/dev/null)" = "static" ] \
    && echo "PASS: the K600 static link mode is passed to every build" \
    || { echo "FAIL: link mode"; failures=$((failures + 1)); }
[ "$(cat "$tmp_evidence/one-built.timeout" 2>/dev/null)" = "1800" ] \
    && echo "PASS: the measured per-step cap is passed to every build" \
    || { echo "FAIL: per-step cap"; failures=$((failures + 1)); }

run_gate one-failed 0 php-cli php-cli
check "one failed package exits 1" 1 $?
grep -q '^php-cli	failed	exit=0$' "$tmp_evidence/one-failed.log" \
    && echo "PASS: failed package row is printed, not hidden" \
    || { echo "FAIL: failed package row"; failures=$((failures + 1)); }

run_gate unknown-package 0 "" not-a-package
check "unknown package fails closed" 2 $?

run_gate timeout-override 0 "" ruby 1234
check "per-step cap override exits 0" 0 $?
[ "$(cat "$tmp_evidence/timeout-override.timeout" 2>/dev/null)" = "1234" ] \
    && echo "PASS: K648_STEP_TIMEOUT overrides the per-step cap" \
    || { echo "FAIL: per-step cap override"; failures=$((failures + 1)); }

run_gate host-llvm 0 "" rustc-cargo
check "host LLVM package exits 0" 0 $?
[ "$(cat "$tmp_evidence/host-llvm.llvm" 2>/dev/null)" = "$tmp/host-llvm/bin/llvm-config|$tmp/host-llvm/bin" ] \
    && echo "PASS: rustc-cargo is pointed at the shared host LLVM tools" \
    || { echo "FAIL: host LLVM environment"; failures=$((failures + 1)); }
[ "$(cat "$tmp_evidence/host-llvm.host-llvm" 2>/dev/null | wc -l)" -eq 1 ] \
    && echo "PASS: the K600 host LLVM helper is reused once" \
    || { echo "FAIL: host LLVM helper reuse"; failures=$((failures + 1)); }
[ "$(cat "$tmp_evidence/host-llvm.host-tools" 2>/dev/null)" = "$(command -v c++)|$(command -v cc)" ] \
    && echo "PASS: rustc-cargo's host-tool stage uses the host C++ and C compilers" \
    || { echo "FAIL: host C++ toolchain environment"; failures=$((failures + 1)); }

run_gate no-host-llvm 0 "" ruby
check "non-LLVM package exits 0" 0 $?
[ "$(cat "$tmp_evidence/no-host-llvm.llvm" 2>/dev/null)" = "|" ] \
    && [ ! -s "$tmp_evidence/no-host-llvm.host-llvm" ] \
    && [ "$(cat "$tmp_evidence/no-host-llvm.host-tools" 2>/dev/null)" = "|" ] \
    && echo "PASS: the host LLVM and host C++ tools are not used for other packages" \
    || { echo "FAIL: host LLVM helper used unnecessarily"; failures=$((failures + 1)); }

run_gate default-order
check "four built packages exit 0" 0 $?
[ "$(wc -l <"$tmp_evidence/default-order.calls")" -eq 4 ] \
    && [ "$(tr '\n' ' ' <"$tmp_evidence/default-order.calls")" = "$lane_packages " ] \
    && echo "PASS: four separate single-package builds in lane order" \
    || { echo "FAIL: default order or invocation count"; failures=$((failures + 1)); }

rm -rf "$tmp/ravenbsd-packages/llvm"
run_gate missing-metadata
check "missing package metadata fails closed" 2 $?

# A package's declared world `needs` must be staged with their own single-package
# build before the package itself; the harness passes a dependency prefix only
# when that dependency's `dest` tree exists.
cat >"$tmp/deps-world.toml" <<'EOF'
[[package]]
name = "php-cli"
needs = ["libxml2"]

[[package]]
name = "libxml2"
needs = ["xz-utils"]

[[package]]
name = "xz-utils"
needs = []
EOF
git -C "$tmp" checkout -q -- ravenbsd-packages/llvm || exit 2
git -C "$tmp" -c user.name=K648 -c user.email=k648@invalid add deps-world.toml || exit 2
git -C "$tmp" -c user.name=K648 -c user.email=k648@invalid commit -qm deps-world || exit 2

dep_evidence=$tmp_evidence/dependency
: >"$tmp_evidence/dependency.calls"
env PATH=$tmp/bin:$PATH \
    K648_ARCH=x86_64 \
    K648_SYSROOT=$tmp/build/x86_64/sysroot \
    K648_PACKAGES=$tmp/ravenbsd-packages \
    K648_EVIDENCE=$dep_evidence \
    K648_RESULTS=$dep_evidence/results \
    K648_OUT=$tmp_evidence/out-dependency \
    K648_CARGO=$tmp/bin/cargo \
    K648_WORLD=$tmp/deps-world.toml \
    K648_STUB_LOG=$tmp_evidence/dependency.calls \
    sh "$tmp/tests/libc/package-lanes/mel/gate.sh" php-cli \
    >"$tmp_evidence/dependency.log" 2>&1
check "dependency then package exits 0" 0 $?
[ "$(tr '\n' ' ' <"$tmp_evidence/dependency.calls")" = "xz-utils libxml2 php-cli " ] \
    && echo "PASS: declared dependencies are staged before the package in dependency order" \
    || { echo "FAIL: dependency staging order"; failures=$((failures + 1)); }

depfail_evidence=$tmp_evidence/depfail
: >"$tmp_evidence/depfail.calls"
env PATH=$tmp/bin:$PATH \
    K648_ARCH=x86_64 \
    K648_SYSROOT=$tmp/build/x86_64/sysroot \
    K648_PACKAGES=$tmp/ravenbsd-packages \
    K648_EVIDENCE=$depfail_evidence \
    K648_RESULTS=$depfail_evidence/results \
    K648_OUT=$tmp_evidence/out-depfail \
    K648_CARGO=$tmp/bin/cargo \
    K648_WORLD=$tmp/deps-world.toml \
    K648_STUB_FAIL_PACKAGE=libxml2 \
    K648_STUB_LOG=$tmp_evidence/depfail.calls \
    sh "$tmp/tests/libc/package-lanes/mel/gate.sh" php-cli \
    >"$tmp_evidence/depfail.log" 2>&1
check "failed dependency fails the gate" 1 $?
[ "$(tr '\n' ' ' <"$tmp_evidence/depfail.calls")" = "xz-utils libxml2 " ] \
    && echo "PASS: the package is not built after a failed dependency" \
    || { echo "FAIL: package built after failed dependency"; failures=$((failures + 1)); }

echo "K648 gate self-test: $failures failure(s)"
[ "$failures" -eq 0 ] || exit 1
