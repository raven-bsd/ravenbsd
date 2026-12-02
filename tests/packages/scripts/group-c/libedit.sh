#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# libedit group C test: load the staged DSO through a real guest consumer and
# resolve its documented API. The built perl package (staged earlier in this
# suite) is the consumer: core DynaLoader calls dlopen/dlsym in the guest. A
# load failure prints the exact dynamic-loader error, which is the result row.
set -eu

base=$(dirname "$PKG_ROOT")
perl="$base/perl/usr/bin/perl"
inc="$base/perl/usr/lib/perl5/5.40.1"
arch="$inc/x86_64-linux"
if ! "$perl" -I"$inc" -I"$arch" -e 'use 5.006' 2> consumer.err; then
    echo "consumer-unavailable: built perl cannot run use 5.006"
    cat consumer.err
    exit 3
fi
"$perl" -I"$inc" -I"$arch" -MDynaLoader -e '
    my $lib = shift;
    my $handle = DynaLoader::dl_load_file($lib, 0)
        or die "dlopen-failed: " . DynaLoader::dl_error() . "\n";
    print "dlopen-ok\n";
    for my $symbol (qw(el_init el_gets history_init history)) {
        DynaLoader::dl_find_symbol($handle, $symbol)
            or die "missing-symbol: $symbol\n";
        print "symbol-ok $symbol\n";
    }
' "$PKG_ROOT/usr/lib/libedit.so.0.0.75"
