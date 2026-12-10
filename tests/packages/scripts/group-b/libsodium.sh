#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libsodium installs only the shared object and headers. Upstream exercises it
# through the `make check` test programs, which are built but not installed;
# the base image carries no C toolchain to link a guest driver. Record the
# installed artifact, then invoke the documented upstream self-test program so
# the row carries the exact absence instead of a silent skip.
set -eu

echo "install-tree: $(ls usr/lib)"
usr/bin/sodium-selftest
