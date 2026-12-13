#!/bin/sh
# Build the C server: build.sh AMALGAMATION-DIR EXT-DIR OUTPUT
# EXT-DIR is the ext/ directory of the SQLite sources: the extensions of
# ext/misc that load_static_extension offers are compiled in, as in
# testfixture (the list is the one in server.c and crates/tcltest).
here=$(cd "$(dirname "$0")" && pwd)
# The extensions include sqlite3ext.h, which must be this version's (the
# amalgamation has it), not a system one.
[ -f "$1/sqlite3ext.h" ] || { echo "build.sh: no sqlite3ext.h in $1" >&2; exit 1; }
gcc -O1 -DSQLITE_CORE -DSQLITE_ENABLE_FTS5 -DSQLITE_ENABLE_RTREE -DSQLITE_ENABLE_GEOPOLY \
  -I"$1" "$here/server.c" "$1/sqlite3.c" \
  "$2/misc/decimal.c" "$2/misc/eval.c" "$2/misc/ieee754.c" "$2/misc/series.c" "$2/misc/wholenumber.c" \
  -lm -lpthread -ldl -o "$3"
