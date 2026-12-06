#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-PY-BUILDER lane: build exactly one named pure-Python fixture package with
# `libc-world build` and require the row to be `built`. The fixture world is a copy
# of the shipped world with row 88 replaced by a frozen `py-fixture` row; the
# fixture package input is generated from tests/fixtures/package-py. The staged
# target python3 dependency provides the site-packages directory the builder must
# derive from the staged interpreter, never from a hardcoded version. This lane
# never passes --all, a subset or a second package name.
#
#   sh tests/libc/package-lanes/steve/py/build.sh
#
#   K600_PY_ARCH       target architecture (default x86_64)
#   K600_PY_SYSROOT    sysroot (default build/<arch>/sysroot)
#   K600_PY_WORLD      shipped world manifest (default libc/ravenlibc/world.toml)
#   K600_PY_WORK       work tree (default /tmp/opencode/k600-py-builder)
#   K600_PY_TARGET_PY  staged target interpreter version (default 3.13)
#   K600_PY_CARGO      cargo command (default cargo)

set -u

if [ "$#" -ne 0 ]; then
    echo "usage: $0" >&2
    exit 2
fi

arch=${K600_PY_ARCH:-x86_64}
script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$script_dir/../../../../.." && pwd)
fixtures=$root/tests/fixtures

SYSROOT=${K600_PY_SYSROOT:-$root/build/$arch/sysroot}
WORLD=${K600_PY_WORLD:-$root/libc/ravenlibc/world.toml}
WORK=${K600_PY_WORK:-/tmp/opencode/k600-py-builder}
TARGET_PY=${K600_PY_TARGET_PY:-3.13}
CARGO=${K600_PY_CARGO:-cargo}

OUT=$WORK/out
RESULTS=$WORK/results
FIXTURE=$WORK/fixture
WORLD_FIXTURE=$FIXTURE/world.toml
PACKAGES=$FIXTURE/packages

for path in "$SYSROOT" "$WORLD" "$fixtures/package-py/setup.py"; do
    if [ ! -e "$path" ]; then
        echo "K600-PY-BUILDER: missing required input $path" >&2
        exit 2
    fi
done
if ! command -v python3 >/dev/null 2>&1; then
    echo "K600-PY-BUILDER: host python3 is required" >&2
    exit 77
fi

rm -rf "$OUT" "$RESULTS" "$FIXTURE"
site=$OUT/$arch/python3/dest/usr/lib/python$TARGET_PY/site-packages
mkdir -p "$site" "$PACKAGES/py-fixture" || exit 2
cd "$root" || exit 2

tarball=package-py-fixture.tar.gz
tar -czf "$PACKAGES/py-fixture/$tarball" -C "$fixtures" package-py || exit 2
sha256=$(sha256sum "$PACKAGES/py-fixture/$tarball" | cut -d ' ' -f 1)

cat > "$PACKAGES/py-fixture/package.toml" <<EOF
name = "py-fixture"
version = "1.0.0"
url = "fixture:$tarball"
license = "BSD-3-Clause"
sha256 = "$sha256"
build = "py"
EOF
printf '%s  %s\n' "$sha256" "$tarball" > "$PACKAGES/py-fixture/SHA256SUMS"

python3 - "$WORLD" "$WORLD_FIXTURE" "$sha256" "$tarball" <<'PY' || exit 2
import re
import sys

source, target, sha, tarball = sys.argv[1:5]
text = open(source, encoding="utf-8").read()
row = f'''[[package]]
n = 88
name = "py-fixture"
tier = 2
build = "py"
version = "1.0.0"
url = "fixture:{tarball}"
sha256 = "{sha}"
tarball = "{tarball}"
needs = ["python3"]
optional = false
stresses = "pure-Python setup.py install path"'''
pattern = re.compile(r"\[\[package\]\]\nn = 88\n.*?(?=\n\[\[package\]\]|\Z)", re.S)
replaced, count = pattern.subn(row, text)
if count != 1:
    sys.exit(f"fixture world: row 88 matched {count} times")
open(target, "w", encoding="utf-8").write(replaced)
PY

timeout 300 "$CARGO" run -q -p libc-world -- build py-fixture \
    --arch "$arch" --jobs 1 --host-alias linux --timeout-secs 300 \
    --world "$WORLD_FIXTURE" --sysroot "$SYSROOT" --packages "$PACKAGES" \
    --out "$OUT" --results "$RESULTS" --keep
rc=$?
case $rc in
    0) ;;
    2|77)
        echo "K600-PY-BUILDER: libc-world infrastructure error (exit $rc)" >&2
        exit "$rc"
        ;;
    *)
        echo "K600-PY-BUILDER: libc-world build invocation failed (exit $rc)" >&2
        exit 1
        ;;
esac

result=$RESULTS/$arch/py-fixture.json
if [ ! -f "$result" ]; then
    echo "K600-PY-BUILDER: missing result $result" >&2
    exit 1
fi
status=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["status"])' "$result")
printf 'py-fixture\t%s\n' "$status"
cat "$result"

script=$OUT/$arch/py-fixture/dest/usr/bin/py-fixture
package=$OUT/$arch/py-fixture/dest/usr/lib/python$TARGET_PY/site-packages/py_fixture/__init__.py
if [ ! -f "$script" ]; then
    echo "K600-PY-BUILDER: missing installed script $script" >&2
    exit 1
fi
if [ ! -f "$package" ]; then
    echo "K600-PY-BUILDER: missing installed module $package" >&2
    exit 1
fi
printf 'installed\t%s\n' "$script"
printf 'installed\t%s\n' "$package"

if [ "$status" != "built" ]; then
    exit 1
fi
exit 0
