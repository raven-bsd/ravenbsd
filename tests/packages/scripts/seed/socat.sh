#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# socat seed test: open one real TCP connection to the image's own sshd
# listener on port 22 and print the SSH identification banner it returns.
# `-t 2` ends the transfer after two idle seconds; sshd keeps the connection
# open after the banner, so without it the one-way copy never finishes.
set -eu

usr/bin/socat1 -t 2 -u TCP:127.0.0.1:22 -
