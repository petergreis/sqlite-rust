#!/usr/bin/env python3
"""Patch a copy of sqlite3.c for tree_golden.c (Phase 6 step 2).

usage: tree_patch.py IN/sqlite3.c OUT/sqlite3.c

The patch makes the grammar actions print, with SQLite's own tree viewer
(treeview.c, in SQLITE_DEBUG builds), the parse trees they hand to the rest
of the compiler, just before handing them over:

  * the SELECT of "cmd ::= select", and the INSERT, UPDATE and DELETE
    statements (sqlite3TreeViewInsert/Update/Delete, as sqlite3Insert and
    friends print them on entry with sqlite3TreeTrace 0x10000, but before
    they change anything), each followed by the RETURNING list, if any;
  * the trees the DDL actions receive: CREATE TABLE ... AS SELECT, column
    DEFAULT, CHECK and GENERATED expressions, key and index lists, views,
    trigger declarations and trigger steps, ATTACH/DETACH, VACUUM INTO,
    the table names of DROP and ALTER TABLE.

Each dump starts with "#rule N" (the grammar rule); pointers in it print as
0 (sqlite3TreeTrace is 0x100000 while it is printed).  Dumps are printed only
while the harness says so (sqlite3TreeHarnessOn) and only by the outermost
parse (not by sqlite3NestedParse or schema loading).  Each outermost parse
starts with a "[[[" line, so that the harness can keep only the last of
sqlite3_prepare's attempts, and records where it stopped (the offset of the
last token it fed the parser) in sqlite3TreeHarnessLastTok.

One change in behaviour: sqlite3MultiValues always builds a multi-row
VALUES as a compound SELECT (UNION ALL), never as a co-routine.  The
co-routine form codes the first rows as the parser goes, so its tree is
not a parse tree (the port's tree tests set `multi_values_compound` to do
the same).  With --keep-multivalues the change is left out: the build the
code tests compare programs with (code.txt) codes VALUES as C does.

Everything else is unchanged.
"""
import re
import sys

KEEP_MV = '--keep-multivalues' in sys.argv
sys.argv = [a for a in sys.argv if a != '--keep-multivalues']

s = open(sys.argv[1], encoding='latin-1').read()


def sub1(old, new, what):
    global s
    if s.count(old) != 1:
        sys.exit('tree_patch.py: %s has changed; update the patch' % what)
    s = s.replace(old, new)


# --- helpers, before the reduce function ----------------------------------
helpers = r'''
int sqlite3TreeHarnessOn = 0;
int sqlite3TreeHarnessDepth = 0;
int sqlite3TreeHarnessLastTok = -1;
#define TH_ON (sqlite3TreeHarnessOn && sqlite3TreeHarnessDepth==1)
/* Pointers print as 0 (sqlite3TreeTrace 0x100000) during a dump. */
#define TH_BEGIN(R) u32 thSaved = sqlite3TreeTrace; sqlite3TreeTrace = 0x100000; \
                    printf("#rule %d\n", R)
#define TH_END sqlite3TreeTrace = thSaved
static void thExpr(const Expr *p){
  if( p==0 ){ printf("(null)\n"); }else{ sqlite3TreeViewExpr(0, p, 0); }
}
static void thList(const ExprList *p){
  if( p==0 ){ printf("(null)\n"); }else{ sqlite3TreeViewExprList(0, p, 0, 0); }
}
static void thSelect(const Select *p){ sqlite3TreeViewSelect(0, p, 0); }
static void thSrc(const SrcList *p){
  if( p==0 ){ printf("(null)\n"); }else{ sqlite3ShowSrcList(p); }
}
static void thIds(const IdList *p){
  if( p==0 ){ printf("(null)\n"); }else{ sqlite3TreeViewIdList(0, p, 0, 0); }
}
static void thUpsert(const Upsert *p){
  if( p==0 ){ printf("(null)\n"); }else{ sqlite3TreeViewUpsert(0, p, 0); }
}
static void thReturning(Parse *pParse){
  if( pParse->bReturning ){
    printf("RETURNING\n");
    thList(pParse->u1.d.pReturning->pReturnEL);
  }
}
'''
sub1('static YYACTIONTYPE yy_reduce(', helpers + 'static YYACTIONTYPE yy_reduce(',
     'yy_reduce')

# --- the reduce actions ----------------------------------------------------
m = re.search(r'/\*{10} Begin reduce actions \*+/(.*?)/\*{10} End reduce actions',
              s, re.S)
if not m:
    sys.exit('tree_patch.py: no reduce actions')
body = m.group(1)
cases = {}
for c in re.finditer(r'      case (\d+): /\* (.*?) \*/', body):
    cases.setdefault(int(c.group(1)), c.group(2))


def at_start(n, rule, code):
    """Insert code at the start of the action of case n (whose rule text
    must be `rule`)."""
    global body
    if cases.get(n) != rule:
        sys.exit('tree_patch.py: rule %d is now %r, not %r' % (n, cases.get(n), rule))
    pat = re.compile(r'(      case %d: /\* [^\n]*\*/[^\n]*\n(?:      case[^\n]*\n)*)\{' % n)
    if len(pat.findall(body)) != 1:
        sys.exit('tree_patch.py: case %d not found once' % n)
    body = pat.sub(lambda mm: mm.group(1) + '{ if( TH_ON ){ TH_BEGIN(%d); %s TH_END; }' % (n, code),
                   body, count=1)


def before(n, rule, call, code):
    """Insert code before `call` in the action of case n."""
    global body
    if cases.get(n) != rule:
        sys.exit('tree_patch.py: rule %d is now %r, not %r' % (n, cases.get(n), rule))
    start = body.index('      case %d: ' % n)
    end = body.index('        break;', start)
    seg = body[start:end]
    if seg.count(call) != 1:
        sys.exit('tree_patch.py: case %d: %r not found once' % (n, call))
    seg = seg.replace(call, 'if( TH_ON ){ TH_BEGIN(%d); %s TH_END; }\n  ' % (n, code) + call)
    body = body[:start] + seg + body[end:]


Y = lambda i, t: 'yymsp[%d].minor.%s' % (i, t)
E, L, S, SRC, IDS, I, U = 'yy454', 'yy14', 'yy555', 'yy203', 'yy132', 'yy144', 'yy122'

# DML
at_start(84, 'cmd ::= select', 'thSelect(%s);' % Y(0, S))
before(152, 'cmd ::= with DELETE FROM xfullname indexed_opt where_opt_ret',
       'sqlite3DeleteFrom(',
       'sqlite3TreeViewDelete(pParse->pWith, %s, %s, 0, 0, 0); thReturning(pParse);'
       % (Y(-2, SRC), Y(0, E)))
before(159, 'cmd ::= with UPDATE orconf xfullname indexed_opt SET setlist from where_opt_ret',
       'sqlite3Update(',
       'sqlite3TreeViewUpdate(pParse->pWith, %s, %s, %s, %s, 0, 0, 0, 0); thReturning(pParse);'
       % (Y(-5, SRC), Y(-2, L), Y(0, E), Y(-6, I)))
before(164, 'cmd ::= with insert_cmd INTO xfullname idlist_opt select upsert',
       'sqlite3Insert(',
       'sqlite3TreeViewInsert(pParse->pWith, %s, %s, %s, 0, %s, %s, 0); thReturning(pParse);'
       % (Y(-3, SRC), Y(-2, IDS), Y(-1, S), Y(-5, I), Y(0, U)))
before(165, 'cmd ::= with insert_cmd INTO xfullname idlist_opt DEFAULT VALUES returning',
       'sqlite3Insert(',
       'sqlite3TreeViewInsert(pParse->pWith, %s, %s, 0, 0, %s, 0, 0); thReturning(pParse);'
       % (Y(-4, SRC), Y(-3, IDS), Y(-6, I)))

# DDL and the rest
at_start(20, 'create_table_args ::= AS select', 'thSelect(%s);' % Y(0, S))
at_start(33, 'ccons ::= DEFAULT scantok term', 'thExpr(%s);' % Y(0, E))
at_start(34, 'ccons ::= DEFAULT LP expr RP', 'thExpr(%s);' % Y(-1, E))
at_start(35, 'ccons ::= DEFAULT PLUS scantok term', 'thExpr(%s);' % Y(0, E))
before(36, 'ccons ::= DEFAULT MINUS scantok term', 'sqlite3AddDefaultValue(', 'thExpr(p);')
before(37, 'ccons ::= DEFAULT scantok ID|INDEXED', 'sqlite3AddDefaultValue(', 'thExpr(p);')
at_start(41, 'ccons ::= CHECK LP expr RP', 'thExpr(%s);' % Y(-1, E))
at_start(42, 'ccons ::= REFERENCES nm eidlist_opt refargs', 'thList(%s);' % Y(-1, L))
at_start(45, 'generated ::= LP expr RP', 'thExpr(%s);' % Y(-1, E))
at_start(46, 'generated ::= LP expr RP ID', 'thExpr(%s);' % Y(-2, E))
at_start(68, 'tcons ::= PRIMARY KEY LP sortlist autoinc RP onconf', 'thList(%s);' % Y(-3, L))
at_start(69, 'tcons ::= UNIQUE LP sortlist RP onconf', 'thList(%s);' % Y(-2, L))
at_start(70, 'tcons ::= CHECK LP expr RP onconf', 'thExpr(%s);' % Y(-2, E))
at_start(71, 'tcons ::= FOREIGN KEY LP eidlist RP REFERENCES nm eidlist_opt refargs '
         'defer_subclause_opt', 'thList(%s); thList(%s);' % (Y(-6, L), Y(-2, L)))
at_start(79, 'cmd ::= DROP TABLE ifexists fullname', 'thSrc(%s);' % Y(0, SRC))
at_start(82, 'cmd ::= createkw temp VIEW ifnotexists nm dbnm eidlist_opt AS select',
         'thList(%s); thSelect(%s);' % (Y(-2, L), Y(0, S)))
at_start(83, 'cmd ::= DROP VIEW ifexists fullname', 'thSrc(%s);' % Y(0, SRC))
at_start(239, 'cmd ::= createkw uniqueflag INDEX ifnotexists nm dbnm ON nm LP sortlist RP '
         'where_opt', 'thList(%s); thExpr(%s);' % (Y(-2, L), Y(0, E)))
at_start(248, 'cmd ::= DROP INDEX ifexists fullname', 'thSrc(%s);' % Y(0, SRC))
at_start(249, 'cmd ::= VACUUM vinto', 'thExpr(%s);' % Y(0, E))
at_start(250, 'cmd ::= VACUUM nm vinto', 'thExpr(%s);' % Y(0, E))
at_start(261, 'trigger_decl ::= temp TRIGGER ifnotexists nm dbnm trigger_time trigger_event '
         'ON fullname foreach_clause when_clause',
         'thIds(yymsp[-4].minor.yy286.b); thSrc(%s); thExpr(%s);' % (Y(-2, SRC), Y(0, E)))
at_start(274, 'trigger_cmd ::= UPDATE orconf xfullname tridxby SET setlist from where_opt '
         'scanpt', 'thSrc(%s); thList(%s); thSrc(%s); thExpr(%s);'
         % (Y(-6, SRC), Y(-3, L), Y(-2, SRC), Y(-1, E)))
at_start(275, 'trigger_cmd ::= scanpt insert_cmd INTO xfullname idlist_opt select upsert '
         'scanpt', 'thSrc(%s); thIds(%s); thSelect(%s); thUpsert(%s);'
         % (Y(-4, SRC), Y(-3, IDS), Y(-2, S), Y(-1, U)))
at_start(276, 'trigger_cmd ::= DELETE FROM xfullname tridxby where_opt scanpt',
         'thSrc(%s); thExpr(%s);' % (Y(-3, SRC), Y(-1, E)))
at_start(277, 'trigger_cmd ::= scanpt select scanpt', 'thSelect(%s);' % Y(-1, S))
at_start(283, 'cmd ::= DROP TRIGGER ifexists fullname', 'thSrc(%s);' % Y(0, SRC))
at_start(284, 'cmd ::= ATTACH database_kw_opt expr AS expr key_opt',
         'thExpr(%s); thExpr(%s); thExpr(%s);' % (Y(-3, E), Y(-1, E), Y(0, E)))
at_start(285, 'cmd ::= DETACH database_kw_opt expr', 'thExpr(%s);' % Y(0, E))
at_start(292, 'cmd ::= ALTER TABLE fullname RENAME TO nm', 'thSrc(%s);' % Y(-3, SRC))
at_start(294, 'alter_add ::= ALTER TABLE fullname ADD kwcolumn_opt nm typetoken',
         'thSrc(%s);' % Y(-4, SRC))
at_start(300, 'cmd ::= ALTER TABLE fullname ADD CONSTRAINT nm CHECK LP expr RP onconf',
         'thSrc(%s); thExpr(%s);' % (Y(-8, SRC), Y(-2, E)))
at_start(301, 'cmd ::= ALTER TABLE fullname ADD CHECK LP expr RP onconf',
         'thSrc(%s); thExpr(%s);' % (Y(-6, SRC), Y(-2, E)))

s = s[:m.start(1)] + body + s[m.end(1):]

# --- sqlite3RunParser: depth, "[[[" and where it stopped ------------------
sub1('''  pParse->rc = SQLITE_OK;
  pParse->zTail = zSql;
''', '''  pParse->rc = SQLITE_OK;
  pParse->zTail = zSql;
  const char *zThStart = zSql;
  int bThOuter = (++sqlite3TreeHarnessDepth==1);
  if( bThOuter && sqlite3TreeHarnessOn ) printf("[[[\\n");
  pParse->sLastToken.z = 0;
''', 'sqlite3RunParser (start)')
sub1('''  db->pParse = pParentParse;
  assert( nErr==0 || pParse->rc!=SQLITE_OK );
  return nErr;
}''', '''  db->pParse = pParentParse;
  if( bThOuter ){
    sqlite3TreeHarnessLastTok =
        pParse->sLastToken.z ? (int)(pParse->sLastToken.z - zThStart) : -1;
  }
  sqlite3TreeHarnessDepth--;
  assert( nErr==0 || pParse->rc!=SQLITE_OK );
  return nErr;
}''', 'sqlite3RunParser (end)')
# The early return when the parser cannot be allocated keeps the depth.
sub1('''  pEngine = sqlite3ParserAlloc(sqlite3Malloc, pParse);
  if( pEngine==0 ){
    sqlite3OomFault(db);
    return SQLITE_NOMEM_BKPT;''', '''  pEngine = sqlite3ParserAlloc(sqlite3Malloc, pParse);
  if( pEngine==0 ){
    sqlite3OomFault(db);
    sqlite3TreeHarnessDepth--;
    return SQLITE_NOMEM_BKPT;''', 'sqlite3RunParser (alloc)')

# --- sqlite3MultiValues: always the compound form --------------------------
if not KEEP_MV:
  sub1('''   || IN_SPECIAL_PARSE
  ){
    /* The co-routine method cannot be used. Fall back to UNION ALL. */''',
     '''   || IN_SPECIAL_PARSE
   || 1 /* tree_patch.py */
  ){
    /* The co-routine method cannot be used. Fall back to UNION ALL. */''',
     'sqlite3MultiValues')

open(sys.argv[2], 'w', encoding='latin-1').write(s)
