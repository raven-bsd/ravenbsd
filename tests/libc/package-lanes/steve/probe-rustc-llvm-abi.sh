#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# ABI probe for rustc-cargo: the C++ object that calls
# llvm::Attribute::getWithAllocSizeArgs must use the same std::optional ABI as
# the host LLVM archive it links against (libstdc++ for the host build).
#
# Usage: sh tests/libc/package-lanes/steve/probe-rustc-llvm-abi.sh

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../../.." && pwd)
out=${K600_LANE_OUT:-/media/bo/Rustworx/work/k600-build}
llvm=$out/host-llvm/19.1.7
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

[ -f "$llvm/lib/libLLVMCore.a" ] || {
    echo "rustc LLVM ABI probe: $llvm/lib/libLLVMCore.a is missing" >&2
    exit 1
}

cxx=${RUSTC_LLVM_CXX:-g++}
grep -q '^+cxx = "g++"$' \
    "$root/tools/libc-world/patches/rustc-cargo/0001-use-the-host-cxx-for-the-rustc-llvm-shims.patch" || {
    echo "rustc LLVM ABI probe: the host-cxx row patch is missing" >&2
    exit 1
}

cat >"$work/probe.cc" <<'EOF'
#include <llvm/IR/Attributes.h>
#include <llvm/IR/LLVMContext.h>
#include <optional>

int main()
{
	llvm::LLVMContext context;
	auto attribute = llvm::Attribute::getWithAllocSizeArgs(context, 1, std::nullopt);
	(void)attribute;
	return 0;
}
EOF

"$cxx" -I"$llvm/include" -std=c++17 -fno-exceptions -fno-rtti \
    -c "$work/probe.cc" -o "$work/probe.o"

caller=$(nm -u "$work/probe.o" | awk '/getWithAllocSizeArgs/ {print $NF}')
callee=$(nm "$llvm/lib/libLLVMCore.a" | awk '/ T .*getWithAllocSizeArgs/ {print $NF; exit}')

[ -n "$caller" ] && [ -n "$callee" ] || {
    echo "rustc LLVM ABI probe: cannot read the getWithAllocSizeArgs symbol" >&2
    exit 1
}

if [ "$caller" != "$callee" ]; then
    printf 'rustc LLVM ABI probe: compiler %s emits\n  %s\nbut the host LLVM defines\n  %s\n' \
        "$cxx" "$caller" "$callee" >&2
    exit 1
fi

echo "rustc LLVM ABI probe: ok ($cxx)"
