#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# make seed test: parse a Makefile and run its recipe. The image has no
# /bin/sh, so the Makefile names the release shell explicitly.
set -eu

printf 'SHELL := /bin/brush\nall:\n\t@printf "make-ok\\n"\n' > Makefile
usr/bin/make -s
