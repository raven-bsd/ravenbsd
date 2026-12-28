#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Select this prefix's compiler even when a host Rust installation is on PATH.
set -eu
bin=$(dirname "$(readlink -f "$0")")
root=$(dirname "$bin")
export RUSTC="$bin/rustc"
export PATH="$bin:$PATH"
exec "$root/libexec/cargo" --config "$root/etc/ravenbsd.toml" "$@"
