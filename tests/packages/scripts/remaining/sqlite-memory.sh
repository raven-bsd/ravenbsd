#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# sqlite K600-133 test: run real SQL against the built sqlite3 engine in an
# in-memory database. This isolates the SQL engine from the persistent-file
# path, which the separate file test exercises.
set -eu

if [ -e "usr/lib/libsqlite3.so.0" ]; then
    cat "usr/lib/libsqlite3.so.0" > /lib/libsqlite3.so.0
fi

work=/tmp/k600-sqlite-memory
rm -rf "$work"
mkdir -p "$work"
usr/bin/sqlite3 :memory: \
    "create table t(id integer primary key, name text); insert into t(name) values ('raven'), ('bsd'); select count(*) || '|' || max(id) from t;" \
    > "$work/query.out"
result=$(cat "$work/query.out")
[ "$result" = "2|2" ] || {
    echo "unexpected sqlite result: $result" >&2
    exit 1
}
usr/bin/sqlite3 :memory: "select 6 * 7;" > "$work/math.out"
[ "$(cat "$work/math.out")" = "42" ]
echo sqlite-memory-sql-ok
