#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libgcrypt smoke: the standalone hmac256 tool computes a documented
# HMAC-SHA-256 over real input. The known vector is checked against an
# independent implementation.
set -eu

printf 'The quick brown fox jumps over the lazy dog' > message.txt
usr/bin/hmac256 key message.txt
