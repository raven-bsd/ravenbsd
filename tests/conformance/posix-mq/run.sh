#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S965 acceptance: pack ravenlibc, build the guest probe and run the normal rows plus both
# controlled mutations in one QEMU boot. The shared runner owns the row result.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

timeout 600 cargo xtask libc-pack --arch x86_64
timeout 600 cargo xtask libc-link --arch x86_64
# The libc-test profile stages the dynamic runtime files as static placeholders for a static
# probe; the initfs verifier compares the staged loader with the freshly linked one, so stage
# the real loader before packing.
mkdir -p build/libc-test
cp build/x86_64/ld-elf.so.1 build/libc-test/ld-elf.so.1
timeout 900 python3 tests/conformance/harness/runner.py \
    --profile libc-test \
    --topic tests/conformance/posix-mq \
    --service posix-mq-conformance
