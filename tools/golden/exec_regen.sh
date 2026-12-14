#!/bin/bash
# Rebuild the results golden file (crates/sqlite3/tests/data/exec.txt)
# from the corpus (/tmp/sg/rcorpus.txt, sql_corpus.py), code_extra.sql and
# exec_extra.sql, with the amalgamation in /home/claude/amal.
G=/home/claude/sqlite-src-rust/tools/golden
# (Built with the extensions the port has built in, for PRAGMA compile_options.)
# (PRAGMA compile_options also lists ENABLE_BYTECODE_VTAB, ENABLE_CARRAY,
# ENABLE_DBPAGE_VTAB, ENABLE_DBSTAT_VTAB, ENABLE_FTS3, ENABLE_FTS4,
# ENABLE_FTS5, ENABLE_GEOPOLY and ENABLE_RTREE, which the port has;
# exec.txt has those rows added by hand, as this build leaves the modules
# out of the other results.  The math and percentile functions are built
# in, as in the port.)
cd /tmp/eg && gcc -O2 -w -DSQLITE_ENABLE_MATH_FUNCTIONS -DSQLITE_ENABLE_PERCENTILE -I/home/claude/amal $G/exec_golden.c -o eg -lm -lpthread || exit 1
python3 $G/code_extra.py $G/code_extra.sql > x1.txt
python3 $G/code_extra.py $G/exec_extra.sql > x2.txt
cat /tmp/sg/rcorpus.txt x1.txt x2.txt > ecorpus.txt
rm -rf w && mkdir w && ./eg /tmp/eg/ecorpus.txt /tmp/eg/w > exec.txt && cp exec.txt /home/claude/sqlite-src-rust/crates/sqlite3/tests/data/exec.txt
