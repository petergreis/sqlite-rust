#!/bin/sh
# Speed of the port against C SQLite: SQLite's own benchmark,
# test/speedtest1.c, linked once with C SQLite (the amalgamation) and once
# with the port's C interface (crates/capi, plus tools/bench/port_shim.c
# for the few functions speedtest1 needs that the interface lacks).  Both
# run the same workload (speedtest1's default "mix1" test sets), and the
# results must be identical (--verify hashes); the table shows each
# test's fastest time over the runs, and the port's time as a multiple of
# C's.
#
# usage: tools/bench/run.sh <amalgamation dir> <speedtest1.c> [runs] [size]
set -e
amal=$1; st1=$2; runs=${3:-3}; size=${4:-100}
here=$(cd "$(dirname "$0")/../.." && pwd)
tmp=$(mktemp -d)
cd "$here"
cargo build --release -p sqlite3-capi
cc -O2 -w -I"$amal" -o "$tmp/st_c" "$st1" "$amal/sqlite3.c" -lpthread -ldl -lm
cc -O2 -w -I"$amal" -o "$tmp/st_port" "$st1" tools/bench/port_shim.c \
  target/release/libsqlite3_capi.a -lpthread -ldl -lm
cd "$tmp"
# Same results?
./st_c --verify --size 10 v.db | grep "Verification Hash" > c.hash; rm -f v.db*
./st_port --verify --size 10 v.db | grep "Verification Hash" > p.hash; rm -f v.db*
if cmp -s c.hash p.hash; then echo "results identical: $(cat c.hash)"; else
  echo "RESULTS DIFFER:"; cat c.hash p.hash; exit 1; fi
i=1
while [ $i -le "$runs" ]; do
  ./st_c --size "$size" b.db > "c$i.txt"; rm -f b.db*
  ./st_port --size "$size" b.db > "p$i.txt"; rm -f b.db*
  i=$((i+1))
done
python3 "$here/tools/bench/compare.py" --c c*.txt --port p*.txt
rm -rf "$tmp"
