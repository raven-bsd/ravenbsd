#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# units group-F test: convert two real quantities with the package's own
# definitions file and print the exact values.
set -eu

defs="$PKG_ROOT/usr/share/units/definitions.units"
[ -s "$defs" ]

value=$("$PKG_ROOT/usr/bin/units" -f "$defs" -t '2 inch' cm)
[ "$value" = "5.08" ]
echo "$value"
"$PKG_ROOT/usr/bin/units" -f "$defs" -t '1 mile' km
