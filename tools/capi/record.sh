#!/bin/sh
# Record crates/capi/tests/data/capi.expected: what tests/c/capi_test.c
# prints when linked with C SQLite.
#
# usage: tools/capi/record.sh <directory with the amalgamation: sqlite3.c, sqlite3.h>
set -e
amal=$1
here=$(cd "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d)
cc -O1 -w -DSQLITE_THREADSAFE=2 -I"$amal" -o "$tmp/capi_test" \
  "$here/crates/capi/tests/c/capi_test.c" "$amal/sqlite3.c" -lpthread -ldl -lm
mkdir "$tmp/d"
"$tmp/capi_test" "$tmp/d" > "$here/crates/capi/tests/data/capi.expected"
rm -rf "$tmp"
echo "wrote crates/capi/tests/data/capi.expected"
