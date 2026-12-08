#!/usr/bin/env python3
"""schema_extra.sql in sql_corpus.py's format: each "# NAME" line starts a
new database ("# schema_extra.sql/NAME"), every other line that is not a
"--" comment is one hex-encoded block.

usage: schema_extra.py schema_extra.sql >> corpus.txt
"""
import sys

for line in open(sys.argv[1], encoding='utf-8'):
    line = line.rstrip('\n')
    if not line or line.startswith('--'):
        continue
    if line.startswith('# '):
        print('# schema_extra.sql/' + line[2:])
    else:
        print(line.encode().hex())
