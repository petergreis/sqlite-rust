#!/bin/sh
# Build the C server: build.sh AMALGAMATION-DIR EXT-DIR OUTPUT
# EXT-DIR is the ext/ directory of the SQLite sources: the extensions of
# ext/misc that load_static_extension offers are compiled in, as in
# testfixture (the list is the one in server.c and crates/tcltest).
here=$(cd "$(dirname "$0")" && pwd)
# The extensions include sqlite3ext.h, which must be this version's (the
# amalgamation has it), not a system one.
[ -f "$1/sqlite3ext.h" ] || { echo "build.sh: no sqlite3ext.h in $1" >&2; exit 1; }
# Extensions with test-only features (SQLITE_TEST), compiled on their own so
# the library is not built for testing.
gcc -c -O1 -DSQLITE_CORE -DSQLITE_TEST -I"$1" "$2/misc/csv.c" -o "$3-csv.o" || exit 1
gcc -c -O1 -DSQLITE_CORE -DSQLITE_TEST -I"$1" "$2/misc/closure.c" -o "$3-closure.o" || exit 1
# The FTS5 test modules (matchinfo, fts5tokenize).
gcc -c -O1 -DSQLITE_CORE -DSQLITE_TEST -DSQLITE_ENABLE_FTS5 -I"$1" -I"$2/fts5" "$2/fts5/fts5_test_mi.c" -o "$3-f5mi.o" || exit 1
gcc -c -O1 -DSQLITE_CORE -DSQLITE_TEST -DSQLITE_ENABLE_FTS5 -I"$1" -I"$2/fts5" "$2/fts5/fts5_test_tok.c" -o "$3-f5tok.o" || exit 1
# The library with the simulated I/O errors of SQLITE_TEST (ioerr_patch.py).
python3 "$here/ioerr_patch.py" "$1/sqlite3.c" "$3-sqlite3.c" "$2/fts3" || exit 1
# Tcl (the FTS3 tokenizer test function builds a Tcl list, as testfixture).
tclinc=$(echo 'puts [::tcl::pkgconfig get includedir,install]' | tclsh)
tcllib=$(echo 'puts [::tcl::pkgconfig get libdir,install]' | tclsh)
tclver=$(echo 'puts [info tclversion]' | tclsh)
gcc -O1 -DSQLITE_CORE -DTCLTEST_IOERR -DTCLTEST_FTS3 -DSQLITE_ENABLE_FTS4 -DSQLITE_DEFAULT_PAGE_SIZE=1024 -DSQLITE_ENABLE_FTS5 -DSQLITE_ENABLE_RTREE -DSQLITE_ENABLE_GEOPOLY \
  -DSQLITE_ENABLE_MATH_FUNCTIONS -DSQLITE_ENABLE_PERCENTILE -DSQLITE_CKSUMVFS_STATIC \
  -DSQLITE_ENABLE_DBSTAT_VTAB -DSQLITE_ENABLE_DBPAGE_VTAB -DSQLITE_ENABLE_BYTECODE_VTAB -DSQLITE_ENABLE_CARRAY -DSQLITE_FTS5_DEBUG \
  -I"$1" -I"$2/fts5" -I"$2/rtree" -I"$tclinc" "$here/server.c" "$3-sqlite3.c" \
  "$2/misc/decimal.c" "$2/misc/eval.c" "$2/misc/ieee754.c" "$2/misc/series.c" "$2/misc/wholenumber.c" \
  "$2/misc/prefixes.c" "$2/misc/qpvtab.c" "$2/misc/randomjson.c" "$2/misc/regexp.c" "$2/misc/remember.c" "$2/misc/stmtrand.c" "$2/misc/strdup.c" "$2/misc/nextchar.c" "$2/misc/spellfix.c" "$2/misc/fuzzer.c" "$2/misc/explain.c" "$2/misc/totype.c" "$2/misc/unionvtab.c" "$2/misc/fileio.c" "$2/misc/normalize.c" "$2/misc/cksumvfs.c" "$2/misc/mmapwarm.c" \
  "$3-csv.o" "$3-closure.o" "$3-f5mi.o" "$3-f5tok.o" -L"$tcllib" -ltcl$tclver -lm -lpthread -ldl -o "$3" && rm -f "$3-sqlite3.c" "$3-csv.o" "$3-closure.o" "$3-f5mi.o" "$3-f5tok.o"
