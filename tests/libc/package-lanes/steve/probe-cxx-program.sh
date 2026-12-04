#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Stage the target libc++/libcxxrt/libunwind packages into the Raven sysroot
# and prove a small C++ program compiles and links with no host C++ headers or
# host C++ runtime in the command line. There is no target run path in this
# lane, so the proof is compile+link plus ELF/symbol inspection.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd -P)
sysroot=${K600_SYSROOT:-$root/build/x86_64/sysroot}
out=${K600_LANE_OUT:-/media/bo/Rustworx/work/k600-build-steve}
driver=${K600_CXX_DRIVER:-$out/x86_64/bin/raven-c++}
work=$(mktemp -d "${TMPDIR:-/tmp}/k600-cxx.XXXXXX")
trap 'rm -rf "$work"' EXIT INT TERM

stage=$out/x86_64
for item in libcxx libcxxrt libunwind; do
    test -d "$stage/$item/dest/usr" || {
        echo "probe-cxx-program: missing staged package $item; run build.sh $item" >&2
        exit 2
    }
done
test -x "$driver" || {
    echo "probe-cxx-program: missing target C++ driver $driver" >&2
    exit 2
}

mkdir -p "$sysroot/usr/include" "$sysroot/usr/lib"
cp -a "$stage/libcxx/dest/usr/include/c++" "$sysroot/usr/include/"
cp -a "$stage/libcxx/dest/usr/lib/libc++.a" "$sysroot/usr/lib/"
cp -a "$stage/libcxxrt/dest/usr/lib/libcxxrt.a" "$sysroot/usr/lib/"
cp -a "$stage/libcxxrt/dest/usr/include/c++/v1/cxxabi.h" "$sysroot/usr/include/c++/v1/"
cp -a "$stage/libunwind/dest/usr/lib/libunwind.a" "$sysroot/usr/lib/"

test -f "$sysroot/usr/include/c++/v1/iostream"
test -f "$sysroot/usr/lib/libc++.a"
test -f "$sysroot/usr/lib/libcxxrt.a"
test -f "$sysroot/usr/lib/libunwind.a"

cat > "$work/probe.cc" <<'EOF'
#include <atomic>
#include <iostream>
#include <stdexcept>
#include <string>

int main()
{
    std::string name = "raven";
    std::atomic<int> counter{0};
    ++counter;
    try {
        throw std::runtime_error("caught");
    } catch (const std::exception &error) {
        std::cout << name << ' ' << error.what() << ' ' << counter.load() << '\n';
    }
    return 0;
}
EOF

"$driver" -v -static -o "$work/probe" "$work/probe.cc" > "$work/compile.log" 2>&1 || {
    cat "$work/compile.log" >&2
    echo "probe-cxx-program: compile or link failed" >&2
    exit 1
}
if grep '/usr/include/c++' "$work/compile.log" | grep -v "$sysroot" | grep -q .; then
    echo "probe-cxx-program: host C++ include path found in the compile command" >&2
    exit 1
fi
if grep -qE '/usr/lib/(x86_64-linux-gnu/)?libstdc\+\+' "$work/compile.log"; then
    echo "probe-cxx-program: host C++ runtime found in the link command" >&2
    exit 1
fi

test -s "$work/probe"
file "$work/probe" | grep -q 'x86-64'
nm "$work/probe" | grep -q ' T __cxa_throw'
nm "$work/probe" | grep -q ' T _ZNKSt3__1'
echo "probe-cxx-program: target libc++ program compiled and linked; no host C++ path in the command"
