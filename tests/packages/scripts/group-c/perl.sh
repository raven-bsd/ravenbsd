#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# perl group C test: run a real program that loads two core modules through
# the staged @INC, sorts numbers and prints the result.
set -eu

export PERL5LIB="$PKG_ROOT/usr/lib/perl5/5.40.1:$PKG_ROOT/usr/lib/perl5/5.40.1/x86_64-linux"
usr/bin/perl -e 'use strict; use warnings; my @v = (3, 1, 2); @v = sort { $a <=> $b } @v; print join(q{,}, @v), qq{\n};'
