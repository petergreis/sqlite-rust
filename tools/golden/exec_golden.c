/*
** Golden data for running SQL (Phase 7): the rows and errors C gives for
** each statement of the corpus.
**
** Runs the statements of a corpus (sql_corpus.py's format) in order, a new
** in-memory database (and a new working directory, WORKDIR/sN) for each
** "# NAME" block, as code_golden.c does, but
** with the unpatched amalgamation of a default build.  For each statement
** it prints
**
**   s HEXSQL
**   h NCOL HEXNAME HEXDECLTYPE ...   the result columns (if a statement)
**   r VALUE ...                      each row
**   > RC HEXERRMSG                   how sqlite3_finalize() ended it
**
** where a VALUE is "n" (NULL), "i" and the integer, "f" and the 16 hex
** digits of the double's bits, "t" and the hex of the UTF-8 text, or "b"
** and the hex of the blob; a missing decltype is "-".  In text and error
** messages the working directory's path is "@W".  A statement that
** runs for more than 200,000 instructions is interrupted (RC 9), and a
** statement whose text failed to compile has no "h" line.  Each statement
** starts with the PRNG seeded with 1.  "now" is 2026-01-15 12:34:56.789
** UTC, and local time is UTC.
**
** Usage: exec_golden CORPUS WORKDIR > exec.txt
*/
#include "sqlite3.c"
#include <stdio.h>
#include <unistd.h>
#include <sys/stat.h>
#include <limits.h>
#include <stdlib.h>

static void hex(const unsigned char *a, int n){
  int i;
  if( n==0 ){ printf("-"); return; }
  for(i=0; i<n; i++) printf("%02x", a[i]);
}

/* The working directory (its real path), which text values and error
** messages show as "@W" so that the data does not depend on where it was
** made. */
static char zWorkPrefix[4096];

/* hex() of text, with the working directory replaced. */
static void hexText(const unsigned char *a, int n){
  static unsigned char zOut[1<<20];
  int nPre = (int)strlen(zWorkPrefix);
  int i = 0, j = 0;
  if( nPre==0 || n>=(int)sizeof(zOut)-4 ){ hex(a, n); return; }
  while( i<n ){
    if( i+nPre<=n && memcmp(&a[i], zWorkPrefix, nPre)==0 ){
      zOut[j++] = '@'; zOut[j++] = 'W';
      i += nPre;
    }else{
      zOut[j++] = a[i++];
    }
  }
  hex(zOut, j);
}

static int unhex(const char *z, char *out){
  int n = 0;
  while( z[0] && z[1] && z[0]!='\n' ){
    unsigned v;
    sscanf(z, "%2x", &v);
    out[n++] = (char)v;
    z += 2;
  }
  out[n] = 0;
  return n;
}

/* "now" is a fixed time (the port's test sets the same one), and local
** time is UTC (SQLITE_TESTCTRL_LOCALTIME_FAULT), so the date functions
** give the same results wherever and whenever the tests run. */
#define FIXED_JD_MS 212635240496789LL   /* 2026-01-15 12:34:56.789 */
static int fixedTimeInt64(sqlite3_vfs *pVfs, sqlite3_int64 *pT){
  (void)pVfs;
  *pT = FIXED_JD_MS;
  return SQLITE_OK;
}
static int fixedTime(sqlite3_vfs *pVfs, double *pR){
  (void)pVfs;
  *pR = FIXED_JD_MS/86400000.0;
  return SQLITE_OK;
}
static int utcLocaltime(const void *pT, void *pTm){
  time_t t = *(const time_t*)pT;
  return gmtime_r(&t, (struct tm*)pTm)==0;
}
static sqlite3_vfs fixedVfs;

static int progressCb(void *p){
  int *pn = (int*)p;
  return ++(*pn) > 2000;
}

static void doStatement(sqlite3 *db, const char *zSql, int nSql){
  sqlite3_stmt *pStmt = 0;
  char *zCopy = sqlite3_mprintf("%.*s", nSql, zSql);
  int rc, i, n = 0;
  sqlite3_test_control(SQLITE_TESTCTRL_PRNG_SEED, 1, (sqlite3*)0);
  printf("s "); hex((const unsigned char*)zCopy, (int)strlen(zCopy)); printf("\n");
  rc = sqlite3_prepare_v2(db, zCopy, -1, &pStmt, 0);
  if( pStmt ){
    int nCol = sqlite3_column_count(pStmt);
    printf("h %d", nCol);
    for(i=0; i<nCol; i++){
      const char *zN = sqlite3_column_name(pStmt, i);
      const char *zT = sqlite3_column_decltype(pStmt, i);
      printf(" ");
      hex((const unsigned char*)zN, zN ? (int)strlen(zN) : 0);
      printf(" ");
      hex((const unsigned char*)zT, zT ? (int)strlen(zT) : 0);
    }
    printf("\n");
    sqlite3_progress_handler(db, 100, progressCb, &n);
    while( (rc = sqlite3_step(pStmt))==SQLITE_ROW ){
      printf("r");
      for(i=0; i<nCol; i++){
        switch( sqlite3_column_type(pStmt, i) ){
          case SQLITE_NULL: printf(" n"); break;
          case SQLITE_INTEGER:
            printf(" i%lld", sqlite3_column_int64(pStmt, i)); break;
          case SQLITE_FLOAT: {
            double r = sqlite3_column_double(pStmt, i);
            unsigned long long u;
            memcpy(&u, &r, 8);
            printf(" f%016llx", u);
            break;
          }
          case SQLITE_TEXT: {
            const unsigned char *z = sqlite3_column_text(pStmt, i);
            printf(" t");
            hexText(z, sqlite3_column_bytes(pStmt, i));
            break;
          }
          default: {
            const unsigned char *z = sqlite3_column_blob(pStmt, i);
            printf(" b");
            hex(z, sqlite3_column_bytes(pStmt, i));
            break;
          }
        }
      }
      printf("\n");
    }
    rc = sqlite3_finalize(pStmt);
    sqlite3_progress_handler(db, 0, 0, 0);
  }
  {
    const char *zMsg = sqlite3_errmsg(db);
    printf("> %d ", rc);
    hexText((const unsigned char*)zMsg, (int)strlen(zMsg));
    printf("\n");
  }
  sqlite3_free(zCopy);
}

int main(int argc, char **argv){
  FILE *in;
  static char zLine[20000], zBlock[10000];
  sqlite3 *db = 0;
  int nScript = 0;
  char zWork[4096];
  if( argc!=3 ){ fprintf(stderr, "usage: %s CORPUS WORKDIR\n", argv[0]); return 1; }
  if( realpath(argv[2], zWork)==0 ){ perror(argv[2]); return 1; }
  snprintf(zWorkPrefix, sizeof(zWorkPrefix), "%s", zWork);
  fixedVfs = *sqlite3_vfs_find(0);
  fixedVfs.xCurrentTimeInt64 = fixedTimeInt64;
  fixedVfs.xCurrentTime = fixedTime;
  sqlite3_vfs_register(&fixedVfs, 1);
  sqlite3_test_control(SQLITE_TESTCTRL_LOCALTIME_FAULT, 2, utcLocaltime);
  in = fopen(argv[1], "r");
  while( fgets(zLine, sizeof(zLine), in) ){
    int n, i, iStart = 0;
    if( zLine[0]=='#' ){
      char zDir[32];
      if( db ) sqlite3_close_v2(db);
      /* Each script works in a directory of its own, so that the files
      ** one leaves do not change what the next one does. */
      sqlite3_snprintf(sizeof(zDir), zDir, "%s/s%d", zWork, ++nScript);
      mkdir(zDir, 0777);
      if( chdir(zDir) ){ perror(zDir); return 1; }
      sqlite3_open(":memory:", &db);
      printf("%s", zLine);
      continue;
    }
    n = unhex(zLine, zBlock);
    for(i=0; i<=n; i++){
      if( i==n || zBlock[i]==';' ){
        char c = zBlock[i+ (i<n)];
        int iEnd = i + (i<n);
        int bOk;
        zBlock[iEnd] = 0;
        bOk = (i==n) || sqlite3_complete(&zBlock[iStart]);
        zBlock[iEnd] = c;
        if( bOk ){
          int j, k = 0;
          for(j=iStart; j<iEnd; j++){
            int t;
            j += sqlite3GetToken((u8*)&zBlock[j], &t) - 1;
            if( t!=TK_SPACE && t!=TK_COMMENT ){ k = 1; break; }
          }
          if( k ) doStatement(db, &zBlock[iStart], iEnd - iStart);
          iStart = iEnd;
        }
      }
    }
  }
  if( db ) sqlite3_close_v2(db);
  return 0;
}
