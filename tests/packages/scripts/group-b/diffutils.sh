#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# diffutils smoke: unified diff of two real files. A difference is exit 1 for
# diff, so the test requires exactly that status and the added line in the
# unified output.
set -eu

printf 'alpha\nbeta\n' > old.txt
printf 'alpha\ngamma\n' > new.txt
if usr/bin/diff -u old.txt new.txt > diff.out; then
    echo "diff reported no difference" >&2
    exit 1
fi
case "$(cat diff.out)" in
    *"+gamma"*) ;;
    *)
        echo "unexpected diff output:" >&2
        cat diff.out >&2
        exit 1
        ;;
esac
echo "diffutils-ok"
