#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# wolfssl group-D test: wolfssl installs no command-line tool, only the shared
# library, headers and the upstream `wolfssl-config` script. The script is the
# package's only executable entry and is a /bin/sh script; this row records
# whether that entry runs in the guest.
set -eu

usr/bin/wolfssl-config --cflags
echo wolfssl-config-ok
