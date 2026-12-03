#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# dash seed test: a second script file, run by the package shell itself.
set -eu

printf 'echo dash-script-ok\n' > inner.sh
usr/bin/dash inner.sh
