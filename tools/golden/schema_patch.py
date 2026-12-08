#!/usr/bin/env python3
"""Patch a copy of sqlite3.c, already patched by tree_patch.py, for
schema_golden.c (Phase 6 step 3).

usage: schema_patch.py IN/sqlite3.c OUT/sqlite3.c

One change: the tree viewer reads pExpr->pAggInfo of every expression,
but a reduced copy (EP_Reduced, EP_TokenOnly: what sqlite3ExprDup with
EXPRDUP_REDUCE makes, as DEFAULT clauses, views and triggers keep) is
allocated without that field, so it read past the end of the allocation
and printed "agg-column[...]" at random.  The patched viewer looks only at
expressions that have the field.
"""
import sys

s = open(sys.argv[1], encoding='latin-1').read()
old = '    if( pExpr->pAggInfo!=0 ){\n      sqlite3_str_appendf(&x, " agg-column[%d]", pExpr->iAgg);'
new = ('    if( !ExprHasProperty(pExpr, EP_Reduced|EP_TokenOnly) && pExpr->pAggInfo!=0 ){\n'
       '      sqlite3_str_appendf(&x, " agg-column[%d]", pExpr->iAgg);')
if s.count(old) != 1:
    sys.exit('schema_patch.py: treeview.c has changed; update the patch')
s = s.replace(old, new)
open(sys.argv[2], 'w', encoding='latin-1').write(s)
