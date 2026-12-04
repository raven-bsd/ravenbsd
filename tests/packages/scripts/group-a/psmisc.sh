#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# psmisc group A test: read the statistics of the running test shell from
# /proc/<pid>/stat with prtstat.
set -eu

usr/bin/prtstat $$
