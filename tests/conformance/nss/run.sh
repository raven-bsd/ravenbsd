#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S961: closed-set NSS policy conformance. The parser, the source/status dispatcher,
# the per-database policy and the identity lookup path are host-only Rust with a fake
# FileSource, so this runs the focused nextest rows, the retained S950 resolver rows
# (including the forced EAI_MEMORY allocation failure) and the freestanding builds.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

cargo nextest run -p raven-libc-nss -p raven-libc-pwd -p raven-libc -E 'test(policy)'
cargo nextest run -p raven-libc-net -E 'test(resolver_identity)'
cargo build -p raven-libc-nss -p raven-libc-pwd --target x86_64-unknown-none

printf 'nss-conformance: PASSED\n'
