#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# Run the S174/S962 socket conformance table. The case's pre steps build the guest against the
# current ravenlibc archive and start the host peer.

set -eu

root=$(CDPATH= cd -- "$(dirname "$0")/../../.." && pwd)
cd "$root"

exec cargo xtask qtest --case tests/conformance/sockets/socket-conformance-tcg.toml
