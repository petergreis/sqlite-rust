#!/usr/bin/env python3
"""ioerr_patch.py IN OUT EXTDIR/fts3: the amalgamation with the parts of
SQLITE_TEST that the TCL tests need, without the rest: the simulated I/O
errors (SimulateIOError in os_unix.c, the sqlite3_io_error_* globals,
disable_simulated_io_errors in the pager) under TCLTEST_IOERR, and the
test code of FTS3 (see below) under TCLTEST_FTS3.  Fails if a block is not
found."""
import os
import sys

src = open(sys.argv[1], encoding="latin-1").read()
G = "#if defined(SQLITE_TEST) || defined(TCLTEST_IOERR)\n"
blocks = [
    # sqliteInt.h: the pager's declarations
    ("#ifdef SQLITE_TEST\nSQLITE_PRIVATE   int *sqlite3PagerStats(Pager*);\n"
     "SQLITE_PRIVATE   void sqlite3PagerRefdump(Pager*);\n"
     "  void disable_simulated_io_errors(void);\n"
     "  void enable_simulated_io_errors(void);\n#else",
     "#ifdef SQLITE_TEST\nSQLITE_PRIVATE   void sqlite3PagerRefdump(Pager*);\n#endif\n"
     + G + "SQLITE_PRIVATE   int *sqlite3PagerStats(Pager*);\n"
     "  void disable_simulated_io_errors(void);\n"
     "  void enable_simulated_io_errors(void);\n#else"),
    # os_common.h: the macros
    ("#if defined(SQLITE_TEST)\nSQLITE_API extern int sqlite3_io_error_hit;\n",
     G + "SQLITE_API extern int sqlite3_io_error_hit;\n"),
    # os.c: the globals
    ("#if defined(SQLITE_TEST)\nSQLITE_API int sqlite3_io_error_hit = 0;",
     G + "SQLITE_API int sqlite3_io_error_hit = 0;"),
    # pcache.c: sqlite3PcacheGetCachesize (for sqlite3PagerStats)
    ("#ifdef SQLITE_TEST\nSQLITE_PRIVATE int sqlite3PcacheGetCachesize(PCache *);",
     G + "SQLITE_PRIVATE int sqlite3PcacheGetCachesize(PCache *);"),
    ("#ifdef SQLITE_TEST\n/*\n** Get the suggested cache-size value.\n*/",
     G + "/*\n** Get the suggested cache-size value.\n*/"),
    # pager.c: nRead, PAGER_INCR and sqlite3PagerStats (btree_pager_stats)
    ("#ifdef SQLITE_TEST\n  int nRead;", G + "  int nRead;"),
    ("#ifdef SQLITE_TEST\nSQLITE_API int sqlite3_pager_readdb_count = 0;",
     G + "SQLITE_API int sqlite3_pager_readdb_count = 0;"),
    ("#ifdef SQLITE_TEST\n/*\n** This routine is used for testing and analysis only.\n*/\n"
     "SQLITE_PRIVATE int *sqlite3PagerStats(",
     G + "/*\n** This routine is used for testing and analysis only.\n*/\n"
     "SQLITE_PRIVATE int *sqlite3PagerStats("),
    # pager.c: disable/enable_simulated_io_errors
    ("#ifdef SQLITE_TEST\nSQLITE_API extern int sqlite3_io_error_pending;\n"
     "SQLITE_API extern int sqlite3_io_error_hit;\nstatic int saved_cnt;",
     G + "SQLITE_API extern int sqlite3_io_error_pending;\n"
     "SQLITE_API extern int sqlite3_io_error_hit;\nstatic int saved_cnt;"),
]
for old, new in blocks:
    if src.count(old) != 1:
        sys.exit("ioerr_patch.py: block not found: " + old.splitlines()[1])
    src = src.replace(old, new)
# FTS3/FTS4 as testfixture builds them (TCLTEST_FTS3): their SQLITE_TEST
# code (the expression and tokenizer test functions, the parentheses
# switch, the node chunk sizes, the 'nodesize=' commands, ...), the fts4term
# table of fts3_term.c and the test tokenizer of fts3_test.c appended.  The
# pointers fts3_tokenizer() passes in blobs are handles instead (1, 2, ...
# in the order first seen), so that the two servers' replies match.
F = "#if defined(SQLITE_TEST) || defined(TCLTEST_FTS3)\n"
a = src.index("/************** Begin file fts3.c ****")
b = src.index("/************** End of fts3_unicode2.c ****")
reg = src[a:b]
reg = reg.replace("#ifdef SQLITE_TEST\n", F)
reg = reg.replace("#if defined(SQLITE_DEBUG) || defined(SQLITE_TEST)\n",
                  "#if defined(SQLITE_DEBUG) || defined(SQLITE_TEST) || defined(TCLTEST_FTS3)\n")
reg = reg.replace("#if defined(SQLITE_DEBUG)||defined(SQLITE_TEST)\n",
                  "#if defined(SQLITE_DEBUG) || defined(SQLITE_TEST) || defined(TCLTEST_FTS3)\n")
reg = reg.replace('#include "tclsqlite.h"', "#include <tcl.h>")
fixes = [
    ("/************** Begin file fts3_tokenizer.c ****",
     "/* tcltest: fts3_tokenizer() pointer handles. */\n"
     "static void *tcltestFts3Ptr[1024]; static int tcltestFts3N = 0;\n"
     "SQLITE_API sqlite3_int64 tcltest_fts3_handle(void *p){\n"
     "  int i; for(i=0; i<tcltestFts3N; i++) if( tcltestFts3Ptr[i]==p ) return i+1;\n"
     "  if( tcltestFts3N<1024 ) tcltestFts3Ptr[tcltestFts3N++] = p;\n"
     "  return tcltestFts3N;\n}\n"
     "SQLITE_API void *tcltest_fts3_ptr(sqlite3_int64 h){\n"
     "  if( h>=1 && h<=tcltestFts3N ) return tcltestFts3Ptr[h-1];\n"
     "  return 0;\n}\n"
     "/************** Begin file fts3_tokenizer.c ****"),
    ("      pPtr = *(void **)sqlite3_value_blob(argv[1]);",
     "      { sqlite3_int64 h; memcpy(&h, sqlite3_value_blob(argv[1]), 8);\n"
     "        pPtr = tcltest_fts3_ptr(h); }"),
    ("    sqlite3_result_blob(context, (void *)&pPtr, sizeof(pPtr), SQLITE_TRANSIENT);",
     "    { sqlite3_int64 h = tcltest_fts3_handle(pPtr);\n"
     "      sqlite3_result_blob(context, (void *)&h, 8, SQLITE_TRANSIENT); }"),
    ("  sqlite3_bind_blob(pStmt, 2, &p, sizeof(p), SQLITE_STATIC);",
     "  { sqlite3_int64 h = tcltest_fts3_handle((void*)p);\n"
     "    sqlite3_bind_blob(pStmt, 2, &h, 8, SQLITE_TRANSIENT); }"),
    # (Tcl's objects need its subsystems, which a testfixture has set up.)
    ("  pRet = Tcl_NewObj();",
     "  { static int bTclInit = 0; if( !bTclInit ){ Tcl_FindExecutable(0); bTclInit = 1; } }\n"
     "  pRet = Tcl_NewObj();"),
    ("      memcpy((void *)pp, sqlite3_column_blob(pStmt, 0), sizeof(*pp));",
     "      { sqlite3_int64 h; memcpy(&h, sqlite3_column_blob(pStmt, 0), 8);\n"
     "        *pp = tcltest_fts3_ptr(h); }"),
]
for old2, new2 in fixes:
    if reg.count(old2) != 1:
        sys.exit("ioerr_patch.py: FTS3 block not found: " + old2[:60])
    reg = reg.replace(old2, new2)
src = src[:a] + reg + src[b:]
ext = os.path.join(os.path.dirname(os.path.abspath(sys.argv[1])), "fts3")
if len(sys.argv) > 3:
    ext = sys.argv[3]
term = open(os.path.join(ext, "fts3_term.c"), encoding="latin-1").read()
term = term.replace('#include "fts3Int.h"', "").replace("#ifdef SQLITE_TEST\n", F)
test = open(os.path.join(ext, "fts3_test.c"), encoding="latin-1").read()
i0 = test.index("#ifdef SQLITE_ENABLE_FTS3\n/******")
i1 = test.index("static int SQLITE_TCLAPI fts3_test_tokenizer_cmd(")
tok = test[i0:i1]
src += "\n#if defined(TCLTEST_FTS3) && defined(SQLITE_ENABLE_FTS3)\n" + term + "\n" + tok + """
static const sqlite3_tokenizer_module tcltestFts3TestModule = {
  1, testTokenizerCreate, testTokenizerDestroy, testTokenizerOpen,
  testTokenizerClose, testTokenizerNext, testTokenizerLanguage
};
/* fts3_test_tokenizer: the handle of the test tokenizer module. */
SQLITE_API sqlite3_int64 tcltest_fts3_test_tokenizer(void){
  return tcltest_fts3_handle((void*)&tcltestFts3TestModule);
}
#endif
"""

# btree_pager_stats of test3.c, for the server.
src += """
#ifdef TCLTEST_IOERR
int tcltest_db_enc(sqlite3 *db){ return ENC(db); }
int tcltest_ndb(sqlite3 *db){ return db->nDb; }
/* btree_varint_test (test3.c): the error, or NULL. */
char *tcltest_varint_test(u32 start, u32 mult, u32 count, u32 incr){
  u64 in, out;
  int n1, n2, i, j;
  unsigned char zBuf[100];
  in = start;
  in *= mult;
  for(i=0; i<(int)count; i++){
    n1 = sqlite3PutVarint(zBuf, in);
    if( n1>9 || n1<1 ){
      return sqlite3_mprintf("putVarint returned %d - should be between 1 and 9", n1);
    }
    n2 = sqlite3GetVarint(zBuf, &out);
    if( n1!=n2 ){
      return sqlite3_mprintf("putVarint returned %d and getVarint returned %d", n1, n2);
    }
    if( in!=out ){
      return sqlite3_mprintf("Wrote 0x%016llx and got back 0x%016llx", in, out);
    }
    if( (in & 0xffffffff)==in ){
      u32 out32;
      n2 = getVarint32(zBuf, out32);
      out = out32;
      if( n1!=n2 ){
        return sqlite3_mprintf("putVarint returned %d and GetVarint32 returned %d", n1, n2);
      }
      if( in!=out ){
        return sqlite3_mprintf("Wrote 0x%016llx and got back 0x%016llx from GetVarint32", in, out);
      }
    }
    for(j=0; j<19; j++){
      sqlite3GetVarint(zBuf, &out);
    }
    in += incr;
  }
  return 0;
}
int tcltest_uses_stmt_journal(sqlite3_stmt *pStmt){
  sqlite3_stmt_readonly(pStmt);
  return ((Vdbe *)pStmt)->usesStmtJournal;
}
int tcltest_pager_stats(sqlite3 *db, int iDb, int *aOut){
  Btree *p;
  int i, *a;
  if( iDb<0 || iDb>=db->nDb || (p = db->aDb[iDb].pBt)==0 ) return 1;
  sqlite3_mutex_enter(db->mutex);
  sqlite3BtreeEnter(p);
  a = sqlite3PagerStats(sqlite3BtreePager(p));
  for(i=0; i<11; i++) aOut[i] = a[i];
  sqlite3BtreeLeave(p);
  sqlite3_mutex_leave(db->mutex);
  return 0;
}
#endif
"""
open(sys.argv[2], "w", encoding="latin-1").write(src)
