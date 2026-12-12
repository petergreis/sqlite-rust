#!/bin/bash
# Rebuild the results golden file (crates/sqlite3/tests/data/exec.txt)
# from the corpus (/tmp/sg/rcorpus.txt, sql_corpus.py), code_extra.sql and
# exec_extra.sql, with the amalgamation in /home/claude/amal.
G=/home/claude/sqlite-src-rust/tools/golden
cd /tmp/eg && gcc -O2 -w -I/home/claude/amal $G/exec_golden.c -o eg -lm -lpthread || exit 1
python3 $G/code_extra.py $G/code_extra.sql > x1.txt
python3 $G/code_extra.py $G/exec_extra.sql > x2.txt
cat /tmp/sg/rcorpus.txt x1.txt x2.txt > ecorpus.txt
rm -rf w && mkdir w && ./eg /tmp/eg/ecorpus.txt /tmp/eg/w > exec.txt && cp exec.txt /home/claude/sqlite-src-rust/crates/sqlite3/tests/data/exec.txt
