#!/bin/sh
# Record the TCL test suite with the C library:
#   record.sh SERVER TESTDIR LOGDIR OUTDIR
# runs every TESTDIR/*.test through run.sh (two at a time), then cuts each
# log to 1 MB and writes it, gzipped, to OUTDIR (crates/tcltest/logs).
here=$(cd "$(dirname "$0")" && pwd)
server=$1; testdir=$2; logdir=$3; out=$4
mkdir -p "$logdir" "$out"
# Left out: bigsort (writes a 3 GB database).  EXTDIR, if set, is the
# source tree's ext/: its R-Tree and FTS5 tests run too, with TESTDIR's
# tester.tcl (fts5unicode3 also reads ext/fts3/unicode).
export TCLTEST_TESTDIR="$testdir"
{ ls "$testdir"/*.test | grep -v '/bigsort.test$'
  [ -n "$EXTDIR" ] && ls "$EXTDIR"/rtree/*.test "$EXTDIR"/fts5/test/*.test
} | xargs -P 2 -I{} "$here/run.sh" "$server" "$logdir" {}
rm -f "$out"/*.log.gz
for f in "$logdir"/*.log; do
  python3 "$here/cap.py" 1000000 "$f" "$out/$(basename "$f").gz"
done
