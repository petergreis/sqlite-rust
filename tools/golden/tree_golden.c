/*
** Golden data for the parse trees (Phase 6 step 2): the grammar actions
** and the tree builders behind them, checked with SQLite's own tree viewer
** (treeview.c).
**
** Reads blocks of SQL (one per line, hex-encoded, from sql_corpus.py),
** splits each into statements with sqlite3_complete, and prepares them one
** after another in an in-memory database (a fresh one for each test file),
** running each so that later statements see the schema the earlier ones
** made.  The amalgamation it includes is patched by tree_patch.py so that
** the grammar actions print the trees they build ("dumps", each starting
** with "#rule N").  For each statement it prints
**
**   s HEXSQL
**   > RC LASTTOK NDUMP ERRMSGHEX
**   d HASH NLINES            (one line per dump)
**
** where LASTTOK is the offset of the last token the parser was given (-1
** for none) and HASH is FNV-1a over the dump's lines.  With TREE_FULL set
** in the environment, each dump is printed whole instead, its lines
** prefixed with "| ".
** When sqlite3_prepare parses again after a schema change, only the last
** parse counts.
**
** Usage: tree_golden CORPUS WORKDIR > tree.txt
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

/* The debugging output that PRAGMA vdbe_listing and friends turn on would
** mix with the trees, so it stays off. */
#define DEBUG_FLAGS (SQLITE_VdbeListing|SQLITE_VdbeTrace|SQLITE_VdbeAddopTrace \
                     |SQLITE_SqlTrace|SQLITE_VdbeEQP|SQLITE_ParserTrace)

static int progressCb(void *p){
  int *pn = (int*)p;
  return ++(*pn) > 2000;
}

/* Print one dump (the text from z to zEnd). */
static void printDump(const char *z, const char *zEnd, int bFull){
  if( bFull ){
    while( z<zEnd ){
      const char *e = memchr(z, '\n', zEnd-z);
      e = e ? e+1 : zEnd;
      printf("| %.*s", (int)(e-z), z);
      if( e[-1]!='\n' ) printf("\n");
      z = e;
    }
  }else{
    u64 h = fnvAdd(0xcbf29ce484222325ULL, z, (size_t)(zEnd-z));
    int nLine = 0;
    const char *p;
    for(p=z; p<zEnd; p++) if( *p=='\n' ) nLine++;
    printf("d %016llx %d\n", (unsigned long long)h, nLine);
  }
}

/* Prepare (and run) one statement, printing its lines. */
static void doStatement(sqlite3 *db, const char *zSql, int nSql){
  char *zBuf = 0;
  size_t nBuf = 0;
  FILE *pMem, *pOut = stdout;
  sqlite3_stmt *pStmt = 0;
  int rc, nDump = 0, bFull = getenv("TREE_FULL")!=0;
  char *z, *zStart, *zCopy = sqlite3_mprintf("%.*s", nSql, zSql);

  db->flags &= ~(u64)DEBUG_FLAGS;
  pMem = open_memstream(&zBuf, &nBuf);
  stdout = pMem;
  sqlite3TreeHarnessOn = 1;
  sqlite3TreeHarnessLastTok = -1;
  rc = sqlite3_prepare_v2(db, zCopy, -1, &pStmt, 0);
  sqlite3TreeHarnessOn = 0;
  fflush(pMem);
  stdout = pOut;

  /* Keep the output of the last parse. */
  zStart = zBuf;
  for(z=zBuf; z && (z = strstr(z, "[[[\n"))!=0; z += 4){
    if( z==zBuf || z[-1]=='\n' ) zStart = z+4;
  }
  for(z=zStart; z && *z; z++){
    if( (z==zStart || z[-1]=='\n') && strncmp(z, "#rule ", 6)==0 ) nDump++;
  }
  printf("s "); hex((const unsigned char*)zCopy, (int)strlen(zCopy)); printf("\n");
  printf("> %d %d %d ", rc, sqlite3TreeHarnessLastTok, nDump);
  hex((const unsigned char*)sqlite3_errmsg(db), (int)strlen(sqlite3_errmsg(db)));
  printf("\n");
  if( zStart ){
    char *zEnd = zStart + strlen(zStart);
    char *zD = 0;
    for(z=zStart; z<=zEnd; z++){
      if( z==zEnd || ((z==zStart || z[-1]=='\n') && strncmp(z, "#rule ", 6)==0) ){
        if( zD ) printDump(zD, z, bFull);
        zD = z;
      }
    }
  }
  fclose(pMem);
  free(zBuf);
  if( pStmt ){
    int n = 0;
    db->flags &= ~(u64)DEBUG_FLAGS;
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
