# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
pattern='[A-Z0-9_]'
rustc -Z unstable-options hello.rs
RUSTFLAGS=-Zbuild-std cargo build
RUSTFLAGS="-Zbuild-std" cargo build
flags=["-Zbuild-std"]
