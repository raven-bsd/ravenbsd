#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S965 acceptance: build the guest probe against ravenlibc and run the normal rows plus both
# controlled mutations on the libc-test image.
#
# The qtest case adds `-cpu max` and a virtio-rng device: child exec needs a qualified
# AT_RANDOM source, which the default qtest CPU does not provide on this host.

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
timeout 600 sh tests/conformance/posix-mq/build.sh
timeout 900 cargo xtask initfs --arch x86_64 --profile libc-test
timeout 120 cargo build -p raven-b70-overlay
timeout 120 target/debug/raven-b70-overlay \
    build/x86_64/initfs.img \
    build/conformance/posix-mq/initfs.img \
    "/bin/conformance-probe=build/conformance/posix-mq/conformance-probe:0755" \
    "/etc/services.d/posix-mq-conformance.toml=tests/conformance/posix-mq/posix-mq-conformance.service.toml:0644" \
    "/etc/svcd.conf=tests/conformance/posix-mq/svcd.conf:0644"
timeout 300 cargo xtask qtest --case tests/conformance/posix-mq/posix-mq-qemu.toml --arch x86_64
