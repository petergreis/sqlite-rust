#!/usr/bin/env python3
"""Statements the test scripts lack, in sql_corpus.py's format (a "# NAME"
line, then one hex-encoded block per line): the lines of code_extra.sql
(the code-generation comparison) or exec_extra.sql (the results
comparison), named after the file.  A "-- # NAME" line starts a new
block (a fresh database), named FILE:NAME.

usage: code_extra.py code_extra.sql >> corpus.txt
"""
import os
import sys

base = os.path.basename(sys.argv[1])
print('# ' + base)
for line in open(sys.argv[1], encoding='utf-8'):
    line = line.rstrip('\n')
    if line.startswith('-- # '):
        print('# ' + base + ':' + line[5:].strip())
        continue
    if not line or line.startswith('--'):
        continue
    print(line.encode().hex())
