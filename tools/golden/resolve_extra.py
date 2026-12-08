#!/usr/bin/env python3
"""Statements for the name-resolution comparison that the test scripts lack,
in sql_corpus.py's format (a "# NAME" line, then one hex-encoded block per
line): the lines of resolve_extra.sql.

usage: resolve_extra.py resolve_extra.sql >> corpus.txt
"""
import sys

print('# resolve_extra.sql')
for line in open(sys.argv[1], encoding='utf-8'):
    line = line.rstrip('\n')
    if not line or line.startswith('--'):
        continue
    print(line.encode().hex())
