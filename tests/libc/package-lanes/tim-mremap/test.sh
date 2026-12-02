#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K655 host harness. The product `raven-libc` platform module is target-only, so
# this standalone lane crate includes the exact source file and runs its host
# tests; it keeps `src/lib.rs` out of the ticket's scope.
#
#   sh tests/libc/package-lanes/tim-mremap/test.sh

set -u

script_dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
cap=${K655_TEST_TIMEOUT:-300}

timeout "$cap" cargo nextest run \
    --manifest-path "$script_dir/Cargo.toml" \
    -p k655-mremap-test \
    -E 'test(mremap)'
