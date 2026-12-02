#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# yasm group-F test: assemble real source into a flat binary whose bytes are the
# two literals, and into an ELF64 object, then print the flat bytes.
set -eu

work=/tmp/k600-yasm
rm -rf "$work"
mkdir -p "$work"
printf 'section .text\n    db 0x41, 0x42\n' > "$work/pair.asm"

"$PKG_ROOT/usr/bin/yasm" -f bin -o "$work/pair.bin" "$work/pair.asm"
[ -s "$work/pair.bin" ]
"$PKG_ROOT/usr/bin/yasm" -f elf64 -o "$work/pair.o" "$work/pair.asm"
[ -s "$work/pair.o" ]

cat "$work/pair.bin"
echo ""
