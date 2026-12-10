#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# S802 entry point: the acceptance command path is stable here while the driver
# lives in scripts/boot-attribution.sh (the ticket's scripts Owns glob).

set -eu
here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
root=$(CDPATH= cd -- "$here/../../.." && pwd -P)
exec sh "$root/scripts/boot-attribution.sh" "$@"
