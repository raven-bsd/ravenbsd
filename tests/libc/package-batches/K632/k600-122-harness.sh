#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K632: run a pinned K600-122 libc-world binary from its own checkout. The
# harness reads its package patches from `tools/libc-world/patches` relative to
# the current directory, so the haproxy POSIX cpu-set patches and the other
# K600-122 package patches only resolve when the process runs in that checkout.
# The checkout and binary are read-only pre-integration inputs; this adapter
# only selects their directory.
#
#   K632_K600_122_CHECKOUT  K600-122 product worktree
#   K632_K600_122_HARNESS   prebuilt libc-world binary from that tree

set -eu

checkout=${K632_K600_122_CHECKOUT:?K632_K600_122_CHECKOUT is required}
harness=${K632_K600_122_HARNESS:?K632_K600_122_HARNESS is required}

cd "$checkout" || exit 2
exec "$harness" "$@"
