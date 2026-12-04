#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# sqlite K600-133 test: create a real database, insert rows and query them with
# the built sqlite3. The library ships in the package dest and is staged into
# the guest /lib so the CLI can load it.
set -eu

if [ -e "usr/lib/libsqlite3.so.0" ]; then
    cat "usr/lib/libsqlite3.so.0" > /lib/libsqlite3.so.0
fi

work=/tmp/k600-sqlite
rm -rf "$work"
mkdir -p "$work"
usr/bin/sqlite3 "$work/test.db" \
    "create table t(id integer primary key, name text); insert into t(name) values ('raven'), ('bsd'); select count(*) || '|' || max(id) from t;" \
    > "$work/query.out"
result=$(cat "$work/query.out")
[ "$result" = "2|2" ] || {
    echo "unexpected sqlite result: $result" >&2
    exit 1
}
usr/bin/sqlite3 "$work/test.db" "select name from t order by id;" > "$work/names.out"
[ "$(cat "$work/names.out")" = "$(printf 'raven\nbsd')" ]
echo sqlite-sql-ok
