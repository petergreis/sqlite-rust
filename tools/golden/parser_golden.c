/*
** Golden data for the parser engine (Phase 6 step 1): Lemon's driver and
** the SQL grammar's tables, checked with C's parser trace.
**
** Reads blocks of SQL (one per line, hex-encoded, from sql_corpus.py: the
** SQL of SQLite's own test scripts), splits each into statements with
** sqlite3_complete, and prepares them one after another in an in-memory
** database (a fresh one for each test file), running each so that later statements see the
** schema the earlier ones made.  Each prepare is traced (PRAGMA
** parser_trace, which needs SQLITE_DEBUG).  For each statement it prints
**
**   s HEXSQL
**   > CLASS NRET PREFIXHASH FULLHASH RC ERRMSGHEX
**
** where the hashes are FNV-1a over the trace lines (without the
** "parser: [[[...]]]" header; when sqlite3_prepare parses again after a
** schema change, only the last parse), NRET is the number of "Return." lines and
** PREFIXHASH covers the trace up to the last of them (before the stack is
** emptied).  CLASS is F when the whole trace must match the port's: the
** statement parsed, or the parser itself stopped it (a syntax error, the
** recursion limit).  It is P when something else stopped it: a grammar
** action (a missing table, say; the port's actions are not written yet),
** or the tokenizer (whose errors are also raised by an action, for a
** malformed number), so only the trace up to that point must match.
**
** The amalgamation it includes must be patched (run_amalgamation.sh does
** it) so that parses nested in a statement's (sqlite3NestedParse, schema
** loading) do not interrupt its trace.
**
** Usage: parser_golden CORPUS WORKDIR > parser.txt
*/
#include "sqlite3.c"
#include <stdio.h>

static u64 fnvAdd(u64 h, const char *z, size_t n){
  size_t i;
  for(i=0; i<n; i++){ h ^= (unsigned char)z[i]; h *= 0x100000001b3ULL; }
  return h;
}

static void hex(const unsigned char *a, int n){
  int i;
  if( a==0 ){ printf("N"); return; }
  if( n==0 ){ printf("-"); return; }
  for(i=0; i<n; i++) printf("%02x", a[i]);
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

static int progressCb(void *p){
  int *pn = (int*)p;
  return ++(*pn) > 2000;
}

/* Prepare (and run) one statement, printing its line pair. */
static void doStatement(sqlite3 *db, const char *zSql, int nSql){
  char *zBuf = 0;
  size_t nBuf = 0;
  FILE *pMem, *pOut = stdout;
  sqlite3_stmt *pStmt = 0;
  int rc, nRet = 0, full;
  u64 hFull = 0xcbf29ce484222325ULL, hPrefix = hFull;
  char *z, *zLine;
  char *zCopy = sqlite3_mprintf("%.*s", nSql, zSql);

  pMem = open_memstream(&zBuf, &nBuf);
  stdout = pMem;
  db->flags |= SQLITE_ParserTrace;
  rc = sqlite3_prepare_v2(db, zCopy, -1, &pStmt, 0);
  db->flags &= ~SQLITE_ParserTrace;
  fflush(pMem);
  stdout = pOut;

  if( getenv("PG_FULL") && strstr(zCopy, getenv("PG_FULL")) ) fputs(zBuf, stderr);  /* debugging */
  /* Hash the trace line by line. */
  full = (rc==SQLITE_OK);
  for(zLine=zBuf; zLine && *zLine; zLine=z){
    size_t n;
    z = strchr(zLine, '\n');
    z = z ? z+1 : zLine + strlen(zLine);
    n = (size_t)(z - zLine);
    if( strncmp(zLine, "parser: [[[", 11)==0 ){
      /* sqlite3_prepare parses again after a schema change: keep the
      ** last attempt. */
      hFull = hPrefix = 0xcbf29ce484222325ULL;
      nRet = 0;
      full = (rc==SQLITE_OK);
      continue;
    }
    if( strncmp(zLine, "parser: ", 8)!=0 ) continue;  /* not a trace line */
    hFull = fnvAdd(hFull, zLine, n);
    if( strncmp(zLine, "parser: Return.", 15)==0 ){ nRet++; hPrefix = hFull; }
    if( strncmp(zLine, "parser: Syntax Error!", 21)==0 ) full = 1;
    if( strncmp(zLine, "parser: Stack Overflow!", 23)==0 ) full = 1;
  }
  if( getenv("PG_FULL") && strstr(zCopy, getenv("PG_FULL")) ){
    fprintf(stderr, "==== %d %016llx\n", nRet, (unsigned long long)hPrefix);
  }
  printf("s "); hex((const unsigned char*)zCopy, (int)strlen(zCopy)); printf("\n");
  printf("> %c %d %016llx %016llx %d ", full ? 'F' : 'P', nRet,
         (unsigned long long)hPrefix, (unsigned long long)hFull, rc);
  hex((const unsigned char*)sqlite3_errmsg(db), (int)strlen(sqlite3_errmsg(db)));
  printf("\n");
  fclose(pMem);
  free(zBuf);
  if( pStmt ){
    int n = 0;
    sqlite3_progress_handler(db, 100, progressCb, &n);
    while( sqlite3_step(pStmt)==SQLITE_ROW ){}
    sqlite3_finalize(pStmt);
    sqlite3_progress_handler(db, 0, 0, 0);
  }
  sqlite3_free(zCopy);
}

int main(int argc, char **argv){
  FILE *in;
  static char zLine[20000], zBlock[10000];
  if( argc!=3 ){ fprintf(stderr, "usage: %s CORPUS WORKDIR\n", argv[0]); return 1; }
  if( chdir(argv[2]) ){ perror(argv[2]); return 1; }
  in = fopen(argv[1], "r");
  sqlite3 *db = 0;
  while( fgets(zLine, sizeof(zLine), in) ){
    int n, i, iStart = 0;
    if( zLine[0]=='#' ){
      /* A new test file: a new database. */
      if( db ) sqlite3_close_v2(db);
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
          /* Skip a remainder that is only space and comments. */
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
