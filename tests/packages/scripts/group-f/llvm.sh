#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# llvm group-F test: compile a real LLVM IR function to assembly with llc and
# print the generated body. The pool build stopped at link and installed
# nothing, so the runner records the empty dest tree before this script runs.
set -eu

work=/tmp/k600-llvm
rm -rf "$work"
mkdir -p "$work"
printf 'define i32 @f() {\nentry:\n  ret i32 42\n}\n' > "$work/f.ll"

"$PKG_ROOT/usr/bin/llc" -filetype=asm "$work/f.ll" -o "$work/f.s"
[ -s "$work/f.s" ]
cat "$work/f.s"
