#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# binutils K600-133 test: assemble a real freestanding source file with the
# built `as`, disassemble the object with the built `objdump`, read its ELF
# header with `readelf`, archive it with `ar` and check the symbol with `nm`.
# Every shared library the tools need ships in the same dest tree.
set -eu

for lib in libbfd-2.44.so libopcodes-2.44.so libctf.so.0 libsframe.so.1 libctf-nobfd.so.0; do
    if [ -e "usr/lib/$lib" ]; then
        cat "usr/lib/$lib" > "/lib/$lib"
    fi
done

work=/tmp/k600-binutils
rm -rf "$work"
mkdir -p "$work"
cat > "$work/start.s" <<'EOF'
	.text
	.globl _start
_start:
	mov $60, %rax
	xor %rdi, %rdi
	syscall
EOF

usr/bin/as -o "$work/start.o" "$work/start.s"
usr/bin/objdump -d "$work/start.o" > "$work/dis.txt"
case "$(cat "$work/dis.txt")" in
    *'mov'*'0x3c'*) ;;
    *)
        echo "objdump did not show the exit syscall number" >&2
        cat "$work/dis.txt" >&2
        exit 1
        ;;
esac
usr/bin/readelf -h "$work/start.o" > "$work/elf.txt"
case "$(cat "$work/elf.txt")" in
    *ELF64*) ;;
    *)
        echo "readelf did not report an ELF64 object" >&2
        exit 1
        ;;
esac
usr/bin/ar rcs "$work/libstart.a" "$work/start.o"
usr/bin/nm "$work/libstart.a" > "$work/nm.txt"
case "$(cat "$work/nm.txt")" in
    *_start*) ;;
    *)
        echo "nm did not find the _start symbol in the archive" >&2
        exit 1
        ;;
esac
echo binutils-as-objdump-ok
