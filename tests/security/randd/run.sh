#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K612 security regression: the rand: server must use the kernel GETRANDOM
# syscall and must not reintroduce a clock/stack/raven-prng fallback.

set -eu
root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

cargo nextest run -p raven-randd -p raven-prng

if grep -R -n -E 'raven_prng|clock_get|seed_from_entropy|\.mix\(' userland/servers/randd/src; then
    echo "randd: forbidden userspace entropy fallback" >&2
    exit 1
fi

echo "randd: kernel GETRANDOM only"
