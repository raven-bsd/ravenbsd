#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# GNU-flavour LLD driver for RavenBSD Rust application PIEs.
set -eu
bin=$(dirname "$(readlink -f "$0")")
usr=$bin/../sysroot/usr
lld=$bin/../../x86_64-unknown-linux-gnu/bin/rust-lld
exec "$lld" "$@" "$usr/lib/Scrt1.o" -L"$usr/lib" -Bdynamic -lc \
	--dynamic-linker=/usr/libexec/ld-elf.so.1 --image-base=0x400000 \
	-z text -z max-page-size=4096 -z common-page-size=4096 \
	-u __rl_fmt_float_impl
