#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Build the S863 short-lived-child instruction-fetch fixture image.
#
# The fixture reproduces the `rsh -c` thread shape that produced the K700
# `fault-regs rip=0x40c1bd` line: a session thread wakes the main thread through a
# futex and returns (THREAD_EXIT) while the main thread returns from `main` and
# exits the process.
set -eu
root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

arch=${RAVEN_QT_ARCH:-x86_64}
case "$arch" in
	x86_64)
		target=x86_64-unknown-none
		rustflags="-C code-model=small -C relocation-model=static -C lto=no -C link-arg=-T$root/userland/linker/x86_64.ld"
		;;
	*)
		printf 'proc-ifetch: unsupported architecture %s\n' "$arch" >&2
		exit 2
		;;
esac

out=build/fixtures/proc-ifetch
mkdir -p "$out"

target_dir=${CARGO_TARGET_DIR:-$root/target}
case "$target_dir" in
	/*) ;;
	*) target_dir="$root/$target_dir" ;;
esac

RUSTFLAGS="$rustflags" CARGO_TARGET_DIR="$target_dir" \
	cargo build -p raven-proc-ifetch --target "$target" --release

cargo run -q -p raven-initfs --features std --example mkinitfs -- \
	"$out/initfs.img" \
	"/init=$target_dir/$target/release/raven-proc-ifetch-init" \
	"/usr/bin/proc-ifetch-child=$target_dir/$target/release/raven-proc-ifetch-child:0755"
