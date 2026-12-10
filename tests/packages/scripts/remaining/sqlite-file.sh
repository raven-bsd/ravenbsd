#!/bin/brush
# SPDX-License-Identifier: BSD-3-Clause
# Copyright (c) 2026, Bo Maryniuk and RavenBSD contributors
#
# sqlite K600-133 test: create a persistent database on the writable UFS root
# and query it back. The row reports the exact sqlite error when the file path
# fails; the in-memory test covers the SQL engine separately.
set -eu

if [ -e "usr/lib/libsqlite3.so.0" ]; then
    cat "usr/lib/libsqlite3.so.0" > /lib/libsqlite3.so.0
fi

work=$PKG_ROOT/k600-sqlite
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
echo sqlite-file-sql-ok
