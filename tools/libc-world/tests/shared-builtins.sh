#!/bin/sh
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# K600-BUILTINS-SHARED: prove that a shared link through the generated
# raven-cc wrapper exports the compiler builtins it uses.

set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../../.." && pwd)
cd "$root"

exec cargo nextest run -p libc-world --test shared_builtins
