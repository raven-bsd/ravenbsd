#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K644: run a pinned K600-122 libc-world binary from its own checkout. The
# harness reads its package patches from `tools/libc-world/patches` relative
# to the current directory, so libpcap's K600-122 ENONET patch only resolves
# when the process runs in that checkout. The checkout and binary are
# read-only pre-integration inputs; this adapter only selects their directory.
#
#   K644_K600_122_CHECKOUT  K600-122 product worktree
#   K644_K600_122_HARNESS   prebuilt libc-world binary from that tree

set -eu

checkout=${K644_K600_122_CHECKOUT:?K644_K600_122_CHECKOUT is required}
harness=${K644_K600_122_HARNESS:?K644_K600_122_HARNESS is required}

cd "$checkout" || exit 2
exec "$harness" "$@"
