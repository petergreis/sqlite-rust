#!/usr/bin/env python3
"""Patch a copy of sqlite3.c, already patched by tree_patch.py and
schema_patch.py, for resolve_golden.c (Phase 6 step 4).

usage: resolve_patch.py IN/sqlite3.c OUT/sqlite3.c

The action of "cmd ::= select" (while the tree harness is on, for the
outermost parse) names its SELECT; sqlite3Select() prints that SELECT once sqlite3SelectPrep() has expanded and resolved it, as "#resolve"
and the tree viewer's picture (pointers as 0).  Nothing else changes.
"""
import sys

s = open(sys.argv[1], encoding='latin-1').read()


def sub1(old, new, what):
    global s
    if s.count(old) != 1:
        sys.exit('resolve_patch.py: %s has changed; update the patch' % what)
    s = s.replace(old, new)


sub1('''int sqlite3Select(
  Parse *pParse,         /* The parser context */''', '''Select *sqlite3ResolveTarget = 0;
int sqlite3Select(
  Parse *pParse,         /* The parser context */''', 'sqlite3Select')
sub1('''  sqlite3SelectPrep(pParse, p, 0);
  if( pParse->nErr ){
    goto select_end;
  }''', '''  sqlite3SelectPrep(pParse, p, 0);
  if( p==sqlite3ResolveTarget ){
    sqlite3ResolveTarget = 0;
    if( pParse->nErr==0 ){
      u32 thSaved = sqlite3TreeTrace;
      sqlite3TreeTrace = 0x100000;
      printf("#resolve\\n");
      sqlite3TreeViewSelect(0, p, 0);
      sqlite3TreeTrace = thSaved;
    }
  }
  if( pParse->nErr ){
    goto select_end;
  }''', 'sqlite3SelectPrep in sqlite3Select')
sub1('''    sqlite3Select(pParse, yymsp[0].minor.yy555, &dest);
  }
  sqlite3SelectDelete(pParse->db, yymsp[0].minor.yy555);''', '''    if( TH_ON ) sqlite3ResolveTarget = yymsp[0].minor.yy555;
    sqlite3Select(pParse, yymsp[0].minor.yy555, &dest);
    if( TH_ON ) sqlite3ResolveTarget = 0;
  }
  sqlite3SelectDelete(pParse->db, yymsp[0].minor.yy555);''', 'the action of cmd ::= select')
open(sys.argv[2], 'w', encoding='latin-1').write(s)
