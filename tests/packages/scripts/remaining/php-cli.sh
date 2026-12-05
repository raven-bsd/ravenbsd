#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# php-cli K600-133 test: evaluate real PHP programs with the built CLI; two
# independent results (integer arithmetic and an array sum) are checked.
set -eu

first=$(usr/bin/php -n -r 'echo 6*7;')
[ "$first" = "42" ] || {
    echo "unexpected php arithmetic: $first" >&2
    exit 1
}
second=$(usr/bin/php -n -r 'echo array_sum(range(1, 5));')
[ "$second" = "15" ] || {
    echo "unexpected php array sum: $second" >&2
    exit 1
}
echo php-cli-eval-ok
