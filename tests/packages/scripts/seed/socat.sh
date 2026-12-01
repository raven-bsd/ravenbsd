#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# socat seed test: open one real TCP connection to the image's own sshd
# listener on port 22 and print the SSH identification banner it returns.
set -eu

usr/bin/socat1 -u TCP:127.0.0.1:22 -
