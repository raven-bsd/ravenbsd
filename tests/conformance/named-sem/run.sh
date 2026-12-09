#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S964 acceptance: the named-semaphore host unit rows, then the release-image conformance
# probe (two processes, unlink, exclusive create, name validation and permission denial).
#
# The qtest case adds `-cpu max` and a virtio-rng device: child exec needs a qualified
# AT_RANDOM source, which the default qtest CPU does not provide on this host.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

timeout 600 cargo nextest run -p raven-libc-platform -E 'test(sem_)'
timeout 600 cargo nextest run -p raven-libc-thread -E 'test(sem)'
timeout 600 sh tests/conformance/named-sem/build.sh
timeout 900 cargo xtask initfs --arch x86_64 --profile libc-test
timeout 120 cargo build -p raven-b70-overlay
timeout 120 target/debug/raven-b70-overlay \
    build/x86_64/initfs.img \
    build/conformance/named-sem/initfs.img \
    "/bin/conformance-probe=build/conformance/named-sem/conformance-probe:0755" \
    "/etc/services.d/named-sem-conformance.toml=tests/conformance/named-sem/named-sem-conformance.service.toml:0644" \
    "/etc/svcd.conf=tests/conformance/named-sem/svcd.conf:0644"
timeout 300 cargo xtask qtest --case tests/conformance/named-sem/named-sem-qemu.toml --arch x86_64
