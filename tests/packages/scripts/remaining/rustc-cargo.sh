#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# rustc-cargo K600-133 test: compile a real Rust source to metadata with the
# built rustc. Metadata emission exercises the parser, type checker and codegen
# pipeline without needing a target linker.
set -eu

work=/tmp/k600-rustc
rm -rf "$work"
mkdir -p "$work"
printf 'fn main() { let value: u32 = 6 * 7; println!("{}", value); }\n' > "$work/hello.rs"
usr/bin/rustc --emit=metadata -o "$work/hello.rmeta" "$work/hello.rs"
[ -s "$work/hello.rmeta" ]
echo rustc-metadata-ok
