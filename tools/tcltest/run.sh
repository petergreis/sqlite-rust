#!/bin/sh
# Run one test file through the harness: run.sh SERVER LOGDIR TESTFILE
# The test runs in /tmp/sqlite-tcltest/<name>, the log goes to
# LOGDIR/<name>.log and the output to LOGDIR/<name>.out.
here=$(cd "$(dirname "$0")" && pwd)
name=$(basename "$3" .test)
dir=/tmp/sqlite-tcltest/$name
rm -rf "$dir" && mkdir -p "$dir" && cd "$dir" || exit 1
TZ=UTC timeout ${TCLTEST_TIMEOUT:-120} tclsh "$here/harness.tcl" "$1" "$2/$name.log" "$3" > "$2/$name.out" 2>&1
echo "exit $?" >> "$2/$name.out"
cd / && rm -rf "$dir"
