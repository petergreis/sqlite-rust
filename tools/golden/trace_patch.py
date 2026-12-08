#!/usr/bin/env python3
"""Patch a copy of sqlite3.c for parser_golden.c.

usage: trace_patch.py IN/sqlite3.c OUT/sqlite3.c

With SQLITE_DEBUG and SQLITE_ParserTrace, sqlite3RunParser traces every
parse, including those nested inside the statement being prepared (code
that sqlite3NestedParse generates, schema loading, virtual-table
declarations), and each nested parse turns the trace off when it ends.
The patch traces only the outermost parse and restores its trace after a
nested one.  It changes nothing else.
"""
import sys

s = open(sys.argv[1], encoding='latin-1').read()
old = '''#ifdef SQLITE_DEBUG
  if( db->flags & SQLITE_ParserTrace ){
    printf("parser: [[[%s]]]\\n", zSql);
    sqlite3ParserTrace(stdout, "parser: ");
  }else{
    sqlite3ParserTrace(0, 0);
  }
#endif'''
new = '''#ifdef SQLITE_DEBUG
  static int nRunParserDepth = 0;
  FILE *pSavedTrace = yyTraceFILE;
  char *zSavedPrompt = yyTracePrompt;
  if( (db->flags & SQLITE_ParserTrace) && nRunParserDepth++==0 ){
    printf("parser: [[[%s]]]\\n", zSql);
    sqlite3ParserTrace(stdout, "parser: ");
  }else{
    sqlite3ParserTrace(0, 0);
  }
#endif'''
old2 = '''  db->pParse = pParentParse;
  assert( nErr==0 || pParse->rc!=SQLITE_OK );
  return nErr;
}'''
new2 = '''  db->pParse = pParentParse;
#ifdef SQLITE_DEBUG
  if( db->flags & SQLITE_ParserTrace ) nRunParserDepth--;
  sqlite3ParserTrace(pSavedTrace, zSavedPrompt);
#endif
  assert( nErr==0 || pParse->rc!=SQLITE_OK );
  return nErr;
}'''
for a in (old, old2):
    if s.count(a) != 1:
        sys.exit('trace_patch.py: sqlite3RunParser has changed; update the patch')
s = s.replace(old, new).replace(old2, new2)
open(sys.argv[2], 'w', encoding='latin-1').write(s)
