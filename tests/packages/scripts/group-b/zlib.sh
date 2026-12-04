#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# zlib installs headers and the shared/static library only. Upstream's smoke
# program is minigzip, which `make install` does not install, and the base
# image carries no C toolchain to link one. Record the installed artifact,
# then invoke that upstream program so the row carries the exact absence
# instead of a silent skip.
set -eu

echo "install-tree: $(ls usr/lib)"
usr/bin/minigzip -h
