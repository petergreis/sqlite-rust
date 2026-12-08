#!/usr/bin/env python3
"""Extract SQL from SQLite's Tcl test scripts, as a corpus for the parser
and compiler comparisons.

usage: sql_corpus.py SQLITE_SRC/test EVERY [FIRST] > corpus.txt

Takes the braced SQL of execsql, catchsql, db eval, do_execsql_test,
do_catchsql_test and do_eqp_test, one block per line, hex-encoded (a block
may hold several statements; the harness splits it), from every EVERY-th
test file (starting with the FIRST-th, default 0), whole, so that a file's statements find the tables its earlier
ones made.  A line "# NAME" starts each file.
"""
import os
import re
import sys

testdir, every = sys.argv[1], int(sys.argv[2])
first = int(sys.argv[3]) if len(sys.argv) > 3 else 0
CMD = re.compile(r'(?:\bexecsql|\bcatchsql|\bdb\s+eval|\bdo_execsql_test\s+\S+|'
                 r'\bdo_catchsql_test\s+\S+|\bdo_eqp_test\s+\S+)\s*\{')


def braced(s, i):
    """The text between the brace at s[i] and its match."""
    depth = 0
    for j in range(i, len(s)):
        c = s[j]
        if c == '\\':
            continue
        if c == '{':
            depth += 1
        elif c == '}':
            depth -= 1
            if depth == 0:
                return s[i + 1:j]
    return None


nfiles = nblocks = 0
seen = set()
names = sorted(n for n in os.listdir(testdir) if n.endswith('.test'))
for name in names[first::every]:
    try:
        s = open(os.path.join(testdir, name), encoding='utf-8').read()
    except UnicodeDecodeError:
        s = open(os.path.join(testdir, name), encoding='latin-1').read()
    print('# ' + name)
    nfiles += 1
    for m in CMD.finditer(s):
        b = braced(s, m.end() - 1)
        if b is None:
            continue
        b = b.strip()
        if not b or len(b) > 8000 or b in seen:
            continue
        seen.add(b)
        print(b.encode('utf-8', 'surrogateescape').hex())
        nblocks += 1
# Statements the scripts lack: the parser stack growing (from 50 entries,
# to 200, 500, 1100 and up to the 2500 limit), overflowing, and input that
# ends early.
print('# synthetic')
synth = []
for k in (10, 30, 60, 150, 300, 700, 1300):
    synth.append('SELECT ' + '(' * k + '1' + ')' * k + ';')
    synth.append('SELECT ' + '-(' * k + 'x' + ')' * k + ';')
for k in (40, 200, 900):
    synth.append('SELECT ' + 'CASE WHEN a THEN ' * k + '1' + ' END' * k + ';')
synth += ['SELECT', 'SELECT 1 +', 'CREATE TABLE', 'SELECT * FROM', 'SELECT (1,',
          'INSERT INTO t VALUES(1', 'SELECT 1 1', 'SELECT * FROM t WHERE',
          'SELECT 1; SELECT 2', 'BEGIN; COMMIT', 'SELECT x FROM t ORDER BY',
          'SELECT a FROM t WINDOW w AS', 'SELECT f(x) OVER', 'SELECT f(x) FILTER (WHERE']
for b in synth:
    print(b.encode().hex())
    nblocks += 1
sys.stderr.write('%d files, %d blocks\n' % (nfiles, nblocks))
