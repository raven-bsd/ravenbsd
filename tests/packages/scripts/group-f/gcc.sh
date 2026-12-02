#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# gcc group-F test: a freestanding C compile with no headers, no libc and no
# linker: the driver runs cc1 over a real source file and writes an object, and
# the test reads the object size back.
set -eu

work=/tmp/k600-gcc
rm -rf "$work"
mkdir -p "$work"
printf 'int f(void) { return 42; }\n' > "$work/f.c"

"$PKG_ROOT/usr/bin/gcc" -c -x c -nostdinc -o "$work/f.o" "$work/f.c"
[ -s "$work/f.o" ]
wc -c < "$work/f.o"
echo "gcc-compile-ok"
