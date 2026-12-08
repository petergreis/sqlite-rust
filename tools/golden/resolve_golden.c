/*
** Golden data for name resolution (Phase 6 step 4): each SELECT statement
** of the corpus, expanded and resolved by sqlite3SelectPrep().
**
** Runs the statements of a corpus (sql_corpus.py's format) in order, as
** tree_golden.c does.  Before each statement it reads the rows each
** schema is read from (as schema_golden.c does) and makes the connection
** forget its schemas, so that the statement reads them again.  The
** amalgamation is patched by tree_patch.py, schema_patch.py and
** resolve_patch.py: the first sqlite3Select() of a "cmd ::= select" prints
** the tree after sqlite3SelectPrep().  For each statement that reached
** "cmd ::= select" it prints
**
**   R/A ID FIELDS...          schema and sqlite_stat1 rows, when first seen
**   s HEXSQL
**   F FLAGS LIKE              the column-name flags; 0 if like() is not
**                             the built-in one
**   B I NAME HASBT FMT MXPAGE  for each database, then its r ID / a ID lines
**   > RC NDUMP ERRMSGHEX
**   d HASH NLINES             the resolved tree, if there is one
**
** With RESOLVE_FULL set, the tree is printed whole ("| " lines).
**
** Each statement starts with the PRNG seeded with 1
** (SQLITE_TESTCTRL_PRNG_SEED), as the port's test does.
**
** Usage: resolve_golden CORPUS WORKDIR > resolve.txt
*/
#include "sqlite3.c"
#include <stdio.h>

static u64 fnvAdd(u64 h, const char *z, size_t n){
  size_t i;
  for(i=0; i<n; i++){ h ^= (unsigned char)z[i]; h *= 0x100000001b3ULL; }
  return h;
}

static void hexOut(FILE *f, const unsigned char *a, int n){
  int i;
  if( a==0 ){ fprintf(f, "N"); return; }
  if( n==0 ){ fprintf(f, "-"); return; }
  for(i=0; i<n; i++) fprintf(f, "%02x", a[i]);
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

/* ---- the rows --------------------------------------------------------- */

/* Rows seen so far: "R"/"A" lines are printed once per distinct row. */
typedef struct Seen Seen;
struct Seen { char *z; int n; int id; Seen *pNext; };
static Seen *aSeen[4096];
static int nSeen = 0;

/* The id of the row (n bytes at z, as printed after the id). */
static int rowId(char cKind, const char *z, int n){
  unsigned h = (unsigned)(fnvAdd(0xcbf29ce484222325ULL, z, n) & 4095);
  Seen *s;
  for(s=aSeen[h]; s; s=s->pNext){
    if( s->n==n && memcmp(s->z, z, n)==0 ) return s->id;
  }
  s = malloc(sizeof(*s));
  s->z = malloc(n+1);
  memcpy(s->z, z, n);
  s->n = n;
  s->id = nSeen++;
  s->pNext = aSeen[h];
  aSeen[h] = s;
  printf("%c %d %.*s\n", cKind, s->id, n, z);
  return s->id;
}

/* Append the query's rows to the memstream f as "KIND HEX HEX ...\n" lines. */
static int readRows(sqlite3 *db, const char *zSql, FILE *f, char cKind){
  sqlite3_stmt *pStmt = 0;
  int n = 0;
  if( sqlite3_prepare_v2(db, zSql, -1, &pStmt, 0) ) return -1;
  while( sqlite3_step(pStmt)==SQLITE_ROW ){
    int i;
    fprintf(f, "%c", cKind);
    for(i=0; i<sqlite3_column_count(pStmt); i++){
      const unsigned char *z = sqlite3_column_text(pStmt, i);
      fprintf(f, " ");
      hexOut(f, z, z ? sqlite3_column_bytes(pStmt, i) : 0);
    }
    fprintf(f, "\n");
    n++;
  }
  sqlite3_finalize(pStmt);
  return n;
}


/* The rows each schema is read from, as "B" lines followed by "r"/"a"
** lines with row ids; the connection then forgets its schemas. */
static char *snapshot(sqlite3 *db){
  char *zSnap = 0, *zOut = 0, *z;
  size_t nSnap = 0, nOut = 0;
  FILE *f = open_memstream(&zSnap, &nSnap), *g;
  u64 savedFlags = db->flags;
  int i;
  db->flags = (db->flags & ~(u64)DEBUG_FLAGS) | SQLITE_WriteSchema | SQLITE_NoSchemaError;
  for(i=0; i<db->nDb; i++){
    Btree *pBt = db->aDb[i].pBt;
    const char *zDb = db->aDb[i].zDbSName;
    char *zSql;
    fprintf(f, "B %d ", i);
    hexOut(f, (const unsigned char*)zDb, (int)strlen(zDb));
    fprintf(f, " %d", pBt!=0);
    if( pBt ){
      sqlite3_stmt *pStmt = 0;
      int mx = 0;
      zSql = sqlite3_mprintf("PRAGMA \"%w\".page_count", zDb);
      if( sqlite3_prepare_v2(db, zSql, -1, &pStmt, 0)==SQLITE_OK
       && sqlite3_step(pStmt)==SQLITE_ROW ){
        mx = sqlite3_column_int(pStmt, 0);
      }
      sqlite3_finalize(pStmt);
      sqlite3_free(zSql);
      fprintf(f, " %d %d\n", db->aDb[i].pSchema->file_format, mx);
      zSql = sqlite3_mprintf(
          "SELECT type,name,tbl_name,rootpage,sql FROM \"%w\".%s ORDER BY rowid",
          zDb, i==1 ? "sqlite_temp_master" : "sqlite_master");
      readRows(db, zSql, f, 'r');
      sqlite3_free(zSql);
      zSql = sqlite3_mprintf("SELECT tbl,idx,stat FROM \"%w\".sqlite_stat1", zDb);
      readRows(db, zSql, f, 'a');
      sqlite3_free(zSql);
    }else{
      fprintf(f, " 0 0\n");
    }
  }
  fclose(f);
  db->flags = savedFlags;
  sqlite3_mutex_enter(db->mutex);
  sqlite3BtreeEnterAll(db);
  sqlite3ResetAllSchemasOfConnection(db);
  sqlite3BtreeLeaveAll(db);
  sqlite3_mutex_leave(db->mutex);
  /* Rows become ids (printing R/A lines for new ones). */
  g = open_memstream(&zOut, &nOut);
  for(z=zSnap; *z; ){
    char *e = strchr(z, '\n');
    int n = (int)(e - z);
    if( z[0]=='r' || z[0]=='a' ){
      int id = rowId(z[0]=='r' ? 'R' : 'A', z+2, n-2);
      fprintf(g, "%c %d\n", z[0], id);
    }else{
      fprintf(g, "%.*s\n", n, z);
    }
    z = e+1;
  }
  fclose(g);
  free(zSnap);
  return zOut;
}

static void doStatement(sqlite3 *db, const char *zSql, int nSql){
  char *zBuf = 0, *zSnap;
  size_t nBuf = 0;
  FILE *pMem, *pOut = stdout;
  sqlite3_stmt *pStmt = 0;
  int rc, bFull = getenv("RESOLVE_FULL")!=0;
  char *z, *zStart, *zRes = 0, *zCopy = sqlite3_mprintf("%.*s", nSql, zSql);
  int bSelect = 0;

  zSnap = snapshot(db);
  {
    /* The connection state the trees depend on: the column-name flags,
    ** and whether like() is still the built-in one (PRAGMA
    ** case_sensitive_like replaces it). */
    FuncDef *pLike = sqlite3FindFunction(db, "like", 2, SQLITE_UTF8, 0);
    char *zF = sqlite3_mprintf("F %llx %d\n",
        (unsigned long long)(db->flags & (SQLITE_FullColNames|SQLITE_ShortColNames)),
        pLike ? (pLike->funcFlags & SQLITE_FUNC_CONSTANT)!=0 : 1);
    char *zNew = sqlite3_mprintf("%s%s", zF, zSnap);
    sqlite3_free(zF);
    free(zSnap);
    zSnap = (char*)malloc(strlen(zNew)+1);
    strcpy(zSnap, zNew);
    sqlite3_free(zNew);
  }
  /* A known PRNG state: column names made unique past three collisions
  ** draw on it. */
  sqlite3_test_control(SQLITE_TESTCTRL_PRNG_SEED, 1, (sqlite3*)0);
  db->flags &= ~(u64)DEBUG_FLAGS;
  pMem = open_memstream(&zBuf, &nBuf);
  stdout = pMem;
  sqlite3TreeHarnessOn = 1;
  rc = sqlite3_prepare_v2(db, zCopy, -1, &pStmt, 0);
  sqlite3TreeHarnessOn = 0;
  fflush(pMem);
  stdout = pOut;

  /* The output of the last parse. */
  zStart = zBuf;
  for(z=zBuf; z && (z = strstr(z, "[[[\n"))!=0; z += 4){
    if( z==zBuf || z[-1]=='\n' ) zStart = z+4;
  }
  for(z=zStart; z && *z; z++){
    if( (z==zStart || z[-1]=='\n') ){
      if( strncmp(z, "#rule 84\n", 9)==0 ) bSelect = 1;
      if( strncmp(z, "#resolve\n", 9)==0 ) zRes = z+9;
    }
  }
  if( bSelect ){
    const char *zMsg = sqlite3_errmsg(db);
    printf("s "); hex((const unsigned char*)zCopy, (int)strlen(zCopy)); printf("\n");
    printf("%s", zSnap);
    printf("> %d %d ", rc, zRes!=0);
    hex((const unsigned char*)zMsg, (int)strlen(zMsg));
    printf("\n");
    if( zRes ){
      char *zEnd = zRes;
      /* The dump runs to the next "#" line or the end. */
      while( *zEnd && !(zEnd[0]=='#' && (zEnd==zRes || zEnd[-1]=='\n')) ) zEnd++;
      if( bFull ){
        for(z=zRes; z<zEnd; ){
          char *e = memchr(z, '\n', zEnd-z);
          e = e ? e+1 : zEnd;
          printf("| %.*s", (int)(e-z), z);
          z = e;
        }
      }else{
        u64 h = fnvAdd(0xcbf29ce484222325ULL, zRes, (size_t)(zEnd-zRes));
        int nLine = 0;
        for(z=zRes; z<zEnd; z++) if( *z=='\n' ) nLine++;
        printf("d %016llx %d\n", (unsigned long long)h, nLine);
      }
    }
  }
  fclose(pMem);
  free(zBuf);
  free(zSnap);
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
