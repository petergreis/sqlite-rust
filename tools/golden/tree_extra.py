#!/usr/bin/env python3
"""Statements for the parse-tree comparison that the test scripts lack, in
sql_corpus.py's format (a "# NAME" line, then one hex-encoded block per
line): the lines of tree_extra.sql, then generated ones (limits).

usage: tree_extra.py tree_extra.sql >> corpus.txt
"""
import sys

print('# tree_extra.sql')
for line in open(sys.argv[1], encoding='utf-8'):
    line = line.rstrip('\n')
    if not line or line.startswith('--'):
        continue
    print(line.encode().hex())
gen = [
    # SQLITE_MAX_EXPR_DEPTH (1000), from either side, and in a subquery
    'SELECT ' + '+'.join(['1'] * 1001) + ';',
    'SELECT ' + '+'.join(['1'] * 999) + ';',
    'SELECT ' + '(' * 300 + '1' + ')' * 300 + ';',
    'SELECT ' + 'abs(' * 600 + '1' + ')' * 600 + ';',
    'SELECT (SELECT ' + '+'.join(['a'] * 998) + ' FROM t1);',
    # SQLITE_MAX_FUNCTION_ARG (1000)
    'SELECT max(' + ','.join(['1'] * 1001) + ');',
    'SELECT max(' + ','.join(['1'] * 1000) + ');',
    # SQLITE_MAX_COMPOUND_SELECT (500)
    ' UNION '.join(['SELECT %d' % i for i in range(501)]) + ';',
    ' UNION ALL '.join(['SELECT %d' % i for i in range(500)]) + ';',
    'VALUES' + ','.join(['(%d)' % i for i in range(600)]) + ';',
    # SQLITE_MAX_SRCLIST (200)
    'SELECT 1 FROM ' + ','.join(['t1 AS x%d' % i for i in range(201)]) + ';',
    'SELECT 1 FROM ' + ','.join(['t1 AS x%d' % i for i in range(200)]) + ';',
    'SELECT 1 FROM ' + ','.join(['t1 AS x%d' % i for i in range(199)]) + ';',
    'UPDATE t1 SET a=1 FROM ' + ','.join(['t2 AS x%d' % i for i in range(199)]) + ';',
    # SQLITE_MAX_COLUMN (2000) in a SET list and an aggregate's ORDER BY
    'UPDATE t1 SET ' + ','.join(['a=%d' % i for i in range(2001)]) + ';',
    'SELECT group_concat(a ORDER BY ' + ','.join(['b'] * 2001) + ') FROM t1;',
    # SQLITE_MAX_VARIABLE_NUMBER (32766)
    'SELECT ?32766, ?32767;',
    'SELECT ' + ','.join([':v%d' % i for i in range(300)]) + ', ?200, :v5, ?;',
]
for g in gen:
    print(g.encode().hex())
