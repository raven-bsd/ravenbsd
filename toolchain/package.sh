#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Assemble already-built Rust dist components and matching libc outputs.
set -eu
here=$(CDPATH= cd -- "$(dirname "$0")" && pwd)
images=${1:?Rust distribution component directory}
runtime=${2:?directory containing per-architecture libc outputs}
archive=${3:?new archive path}
host=x86_64-unknown-linux-gnu
compiler=$images/rustc/$host/image
cargo=$images/cargo/$host/image
test ! -e "$archive" && test ! -L "$archive" || {
	printf 'refusing existing archive: %s\n' "$archive" >&2
	exit 1
}
stage=$(mktemp -d "$(dirname "$archive")/toolchain-package.XXXXXX")
for tool in "$compiler/bin/rustc" "$compiler/lib/rustlib/$host/bin/rust-lld" "$cargo/bin/cargo"; do
	test -x "$tool" || { printf 'missing executable: %s\n' "$tool" >&2; exit 1; }
done
install -Dm755 "$cargo/bin/cargo" "$stage/libexec/cargo"
install -Dm755 "$here/cargo.sh" "$stage/bin/cargo"
install -Dm644 "$here/cargo-targets.toml" "$stage/etc/ravenbsd.toml"
cp -a "$cargo/share" "$stage/"
cp -a "$cargo/etc/." "$stage/etc/"
set -- -C "$compiler" .
for target in "$host" x86_64-unknown-ravenbsd aarch64-unknown-ravenbsd; do
	image=$images/rust-std/$target/image
	ls "$image/lib/rustlib/$target/lib"/libstd-*.rlib >/dev/null 2>&1 || {
		printf 'missing standard library for %s\n' "$target" >&2
		exit 1
	}
	set -- "$@" -C "$image" .
	[ "$target" != "$host" ] || continue
	src=$runtime/${target%%-*}/sysroot
	for file in usr/include/stdio.h usr/include/unistd.h usr/include/sys/types.h \
		usr/lib/libc.a usr/lib/libc.so usr/lib/libm.so usr/lib/libpthread.so \
		lib/libc.so.1 libexec/ld-elf.so.1; do
		test -s "$src/$file" || { printf 'missing %s: %s\n' "$target" "$file" >&2; exit 1; }
	done
	for crt in crt1 Scrt1 rcrt1 crti crtn crtbegin crtbeginS crtend; do
		test -s "$src/usr/lib/$crt.o" || { printf 'missing %s: %s.o\n' "$target" "$crt" >&2; exit 1; }
	done
	dest=$stage/lib/rustlib/$target
	usr=$dest/sysroot/usr
	mkdir -p "$usr/libexec"
	cp -a "$src/usr/include" "$src/usr/lib" "$usr/"
	# libc-link's build layout is internal. The distributed sysroot mirrors the OS.
	install -m755 "$src/lib/libc.so.1" "$usr/lib/"
	install -m755 "$src/libexec/ld-elf.so.1" "$usr/libexec/"
	install -Dm755 "$here/raven-ld.sh" "$dest/bin/raven-ld"
done
tar -czf "$archive" "$@" -C "$stage" .
gzip -t "$archive"
