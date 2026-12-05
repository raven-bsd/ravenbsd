#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# binutils K600-133 test: read a real ELF image with the built readelf, then
# assemble and disassemble a freestanding source. The assembly tools need
# libbfd; when the loader cannot resolve libbfd's own libsframe dependency the
# test reports that exact exit instead of hiding it.
set -eu

usr/bin/readelf -h /bin/true > /tmp/k600-readelf.txt 2>&1
case "$(cat /tmp/k600-readelf.txt)" in
    *'ELF64'*) ;;
    *)
        cat /tmp/k600-readelf.txt >&2
        exit 1
        ;;
esac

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
status=0
usr/bin/as -o "$work/start.o" "$work/start.s" > "$work/as.out" 2>&1 || status=$?
if [ "$status" -ne 0 ]; then
    printf 'assemble unavailable: as exit %s\n' "$status" >&2
    cat "$work/as.out" >&2 || true
    exit 1
fi
usr/bin/objdump -d "$work/start.o" > "$work/dis.txt" 2>&1
case "$(cat "$work/dis.txt")" in
    *'mov'*'0x3c'*) echo binutils-readelf-objdump-ok ;;
    *)
        cat "$work/dis.txt" >&2
        exit 1
        ;;
esac
