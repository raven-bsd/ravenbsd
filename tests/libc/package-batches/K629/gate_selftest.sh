#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Self-test for the K629 acceptance gate. It drives the real gate.sh against a
# stub libc-world harness and a temporary product root, so the gate contract is
# exercised without building the eleven real packages:
#
#   * all eleven built results exit 0 and print one line per package;
#   * a failed package exits 1 and keeps its red row (mutation: not hidden);
#   * a built row without the retained binary exits 1 (mutation of the
#     zero-staged-bytes path);
#   * missing package metadata and a missing world manifest fail closed (exit 2);
#   * a dirty product tree fails closed before any sysroot work (exit 2).
#
# The stub only imitates the external harness/package inputs; gate.sh itself,
# its result parsing and its exit codes are the code under test.

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
gate=$script_dir/gate.sh
overlay=$script_dir/harness-overlay
tmp=$(mktemp -d "${TMPDIR:-/tmp}/k629-selftest.XXXXXX") || exit 2
trap 'rm -rf "$tmp"' EXIT INT TERM

packages="zsh mksh toybox procps-ng psmisc diffutils gawk make xz-utils snappy pigz"
deps="ncurses zlib libcxxrt libunwind libcxx"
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
    name=$1
    product=$tmp/$name-product
    run=$tmp/$name-run
    mkdir -p "$product/tests/libc/package-batches/K629" \
        "$product/tools/libc-world/patches/example" \
        "$product/build/x86_64/sysroot" \
        "$product/ravenbsd-packages" \
        "$product/bin" "$run"
    cp "$gate" "$product/tests/libc/package-batches/K629/gate.sh" || exit 2
    cp -a "$overlay" "$product/tests/libc/package-batches/K629/harness-overlay" || exit 2
    cat >"$product/tests/libc/package-batches/K629/world.k629.toml" <<'EOF'
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
schema = 1
freeze = "fixture"
EOF
    : >"$product/build/x86_64/libc.stamp"
    : >"$product/build/x86_64/libc-dso.stamp"
    : >"$product/bin/ld.lld"
    chmod +x "$product/bin/ld.lld"
    for package in $packages $deps; do
        mkdir -p "$product/ravenbsd-packages/$package"
        cat >"$product/ravenbsd-packages/$package/package.toml" <<EOF
name = "$package"
version = "1.0"
url = "https://example.invalid/$package.tar.gz"
license = "BSD-3-Clause"
sha256 = "0000000000000000000000000000000000000000000000000000000000000000"
build = "ac"
EOF
    done

    cat >"$product/bin/cargo" <<'EOF'
#!/bin/sh
for arg in "$@"; do
    case $arg in
        xtask) exit 0 ;;
    esac
done
exit 0
EOF
    chmod +x "$product/bin/cargo"

    cat >"$product/bin/libc-world" <<'EOF'
#!/bin/sh
package=
arch=
out=
results=
previous=
for value in "$@"; do
    case $previous in
        --arch) arch=$value ;;
        --out) out=$value ;;
        --results) results=$value ;;
    esac
    if [ "$previous" = "build" ]; then
        package=$value
    fi
    previous=$value
done
if [ -z "$package" ] || [ -z "$arch" ] || [ -z "$out" ] || [ -z "$results" ]; then
    exit 2
fi
mkdir -p "$results/$arch" "$out/$arch/$package/src" || exit 2
case $package in
    ncurses|zlib|libcxxrt|libunwind|libcxx)
        mkdir -p "$out/$arch/$package/dest/usr/lib" "$out/$arch/$package/dest/usr/include/c++/v1"
        : >"$out/$arch/$package/dest/usr/lib/libcxxrt.a"
        : >"$out/$arch/$package/dest/usr/lib/libunwind.a"
        : >"$out/$arch/$package/dest/usr/lib/libc++.a"
        : >"$out/$arch/$package/dest/usr/include/c++/v1/vector"
        ;;
esac
# Every package gets the retained binary the gate may check, except the
# deliberate no-binary mutation.
if [ "${K629_STUB_NO_PIGZ:-0}" = 1 ] && [ "$package" = "pigz" ]; then
    :
else
    printf '#!/bin/sh\nexit 0\n' >"$out/$arch/$package/src/$package"
    chmod +x "$out/$arch/$package/src/$package"
fi
if [ "${K629_STUB_FAIL:-}" = "$package" ]; then
    printf '{"name":"%s","status":"failed"}\n' "$package" >"$results/$arch/$package.json"
else
    printf '{"name":"%s","status":"built"}\n' "$package" >"$results/$arch/$package.json"
fi
exit 0
EOF
    chmod +x "$product/bin/libc-world"

    git -C "$product" init -q || exit 2
    git -C "$product" -c user.name=K629 -c user.email=k629@invalid add -A || exit 2
    git -C "$product" -c user.name=K629 -c user.email=k629@invalid commit -qm fixture || exit 2
}

run_gate() {
    product=$1
    run=$2
    shift 2
    env PATH=$product/bin:$PATH \
        K629_ARCH=x86_64 \
        K629_SYSROOT=$product/build/x86_64/sysroot \
        K629_PACKAGES=$product/ravenbsd-packages \
        K629_EVIDENCE=$run/evidence \
        K629_RESULTS=$run/evidence/results \
        K629_DEPS_RESULTS=$run/evidence/deps-results \
        K629_OUT=$run/out \
        K629_CARGO=$product/bin/cargo \
        K629_LIBC_WORLD=$product/bin/libc-world \
        K629_HARNESS_REV=fixture \
        K629_WORLD=$product/tests/libc/package-batches/K629/world.k629.toml \
        "$@" sh "$product/tests/libc/package-batches/K629/gate.sh" \
        >"$run/gate.log" 2>&1
}

make_fixture green
run_gate "$tmp/green-product" "$tmp/green-run"
check "eleven built packages exit 0" 0 $?
[ "$(grep -c '	built	exit=0$' "$tmp/green-run/evidence/results.tsv" 2>/dev/null)" -eq 11 ] \
    && echo "PASS: eleven per-package result lines" \
    || { echo "FAIL: per-package result lines"; failures=$((failures + 1)); }

make_fixture red
run_gate "$tmp/red-product" "$tmp/red-run" env K629_STUB_FAIL=gawk
check "one failed package exits 1" 1 $?
grep -q '^gawk	failed	exit=0$' "$tmp/red-run/evidence/results.tsv" \
    && echo "PASS: failed package row is printed, not hidden" \
    || { echo "FAIL: failed package row"; failures=$((failures + 1)); }

make_fixture no-binary
run_gate "$tmp/no-binary-product" "$tmp/no-binary-run" env K629_STUB_NO_PIGZ=1
check "a built row without its binary exits 1" 1 $?
grep -q '^pigz	missing-binary	exit=0$' "$tmp/no-binary-run/evidence/results.tsv" \
    && echo "PASS: zero-staged-bytes row is not trusted" \
    || { echo "FAIL: missing-binary row"; failures=$((failures + 1)); }

make_fixture no-metadata
rm -rf "$tmp/no-metadata-product/ravenbsd-packages/psmisc"
git -C "$tmp/no-metadata-product" -c user.name=K629 -c user.email=k629@invalid add -A || exit 2
git -C "$tmp/no-metadata-product" -c user.name=K629 -c user.email=k629@invalid commit -qm no-psmisc || exit 2
run_gate "$tmp/no-metadata-product" "$tmp/no-metadata-run"
check "missing package metadata fails closed" 2 $?
grep -q 'missing package metadata' "$tmp/no-metadata-run/gate.log" \
    && echo "PASS: missing metadata names the package input" \
    || { echo "FAIL: missing metadata message"; failures=$((failures + 1)); }

make_fixture no-world
mv "$tmp/no-world-product/tests/libc/package-batches/K629/world.k629.toml" "$tmp/absent.toml"
git -C "$tmp/no-world-product" -c user.name=K629 -c user.email=k629@invalid add -A || exit 2
git -C "$tmp/no-world-product" -c user.name=K629 -c user.email=k629@invalid commit -qm no-world || exit 2
run_gate "$tmp/no-world-product" "$tmp/no-world-run"
check "missing world manifest fails closed" 2 $?

make_fixture dirty
: >"$tmp/dirty-product/untracked"
run_gate "$tmp/dirty-product" "$tmp/dirty-run"
check "dirty product tree fails closed" 2 $?

echo "K629 gate self-test: $failures failure(s)"
[ "$failures" -eq 0 ] || exit 1
