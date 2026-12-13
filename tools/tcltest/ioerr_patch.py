#!/usr/bin/env python3
"""ioerr_patch.py IN OUT: the amalgamation with the simulated I/O errors of
SQLITE_TEST (SimulateIOError in os_unix.c, the sqlite3_io_error_* globals,
disable_simulated_io_errors in the pager) compiled in under TCLTEST_IOERR,
without the rest of SQLITE_TEST.  Fails if a block is not found."""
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
# btree_pager_stats of test3.c, for the server.
src += """
#ifdef TCLTEST_IOERR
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
