#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Exercise only the extracted prefix, with a fresh Cargo home and an external app.
set -eu
archive=$(realpath "${1:?path to the packaged toolchain}")
work=$(mktemp -d "${2:?scratch directory}/relocation.XXXXXX")
work=$(realpath "$work")
prefix="$work/RavenBSD toolchain"
mkdir -p "$prefix" "$work/app/src" "$work/home"
tar -xzf "$archive" -C "$prefix"
cd "$work/app"
cat > Cargo.toml <<'EOF'
[package]
name = "raven-link-test"
version = "0.1.0"
edition = "2024"
[workspace]
EOF
cat > src/main.rs <<'EOF'
fn main() {
    println!("RavenBSD: {:?}", std::fs::read_to_string("/etc/motd"));
}
EOF
for arch in aarch64 x86_64; do
	target=$arch-unknown-ravenbsd
	usr=$prefix/lib/rustlib/$target/sysroot/usr
	env -i HOME="$work/home" PATH=/usr/bin:/bin LC_ALL=C \
		"$prefix/bin/cargo" build --offline --release --target "$target"
	app=target/$target/release/raven-link-test
	case $arch in
		aarch64) machine=AArch64 ;;
		x86_64) machine='Advanced Micro Devices X86-64' ;;
	esac
	for elf in "$app" "$usr/lib/Scrt1.o" "$usr/lib/libc.so.1" "$usr/libexec/ld-elf.so.1"; do
		LC_ALL=C readelf -h "$elf" | grep -Eq "Machine: +$machine$" || {
			printf 'incorrect machine for %s: %s\n' "$target" "$elf" >&2
			exit 1
		}
	done
	LC_ALL=C readelf -W -l -d "$app" > "$work/$arch.elf"
	grep -Fq 'Requesting program interpreter: /usr/libexec/ld-elf.so.1]' "$work/$arch.elf"
	grep -Eq 'NEEDED.*\[libc\.so\.1\]' "$work/$arch.elf"
	grep -Eq 'FLAGS_1.*PIE' "$work/$arch.elf"
	grep -q GNU_RELRO "$work/$arch.elf"
	if grep -Eq 'TEXTREL|LOAD .*RWE' "$work/$arch.elf"; then
		printf 'invalid load permissions or TEXTREL for %s\n' "$target" >&2
		exit 1
	fi
	printf 'toolchain: standalone %s link verified\n' "$target"
done
