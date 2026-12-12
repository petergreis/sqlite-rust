/*
** Golden data for code generation (Phase 6 steps 5 to 8): the program C
** compiles for each statement of the corpus.
**
** Runs the statements of a corpus (sql_corpus.py's format) in order, as
** resolve_golden.c does, with the same schema snapshot before each one
** (the schemas are then forgotten, so that the statement reads them
** again) and the same connection state line.  The amalgamation is patched
** by tree_patch.py and schema_patch.py.  For each statement (each SELECT,
** INSERT, UPDATE and DELETE until step 7; every statement from step 8 on)
** it prints
**
**   s HEXSQL
**   F FLAGS LIKE ENC AUTOCOMMIT  as resolve_golden.c, and whether the
**                             connection is in autocommit mode
**   B ... / r ID / a ID       as resolve_golden.c
**   > RC NOP ERRMSGHEX        NOP: the number of instructions (0 on error)
**   p HASH                    a hash of the listing, if there is a program
**
** The listing has one line per instruction: the opcode's name, P1, P2,
** P3, P4 as sqlite3VdbeDisplayP4 shows it, P5 in hex, and the comment
** (SQLITE_DEBUG turns comments on; its OP_ReleaseReg instructions are
** turned off, as release builds do not have them).  With CODE_FULL set, the listing is
** printed whole ("| " lines) instead of its hash.
**
** Each statement starts with the PRNG seeded with 1, as the port's test
** does.
**
** Usage: code_golden CORPUS WORKDIR > code.txt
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
      {
        /* The pager and b-tree settings pragmas read (step 8f): page size,
        ** secure_delete, locking mode, journal size limit, auto_vacuum,
        ** spill size, the mmap size file-control's result and value,
        ** safety level and cache size. */
        Pager *pPager = sqlite3BtreePager(pBt);
        sqlite3_int64 sz = -1;
        int rcMmap = sqlite3_file_control(db, zDb, SQLITE_FCNTL_MMAP_SIZE, &sz);
        int pgsz, secdel, lockmode, av, spill;
        i64 jsl;
        sqlite3_mutex_enter(db->mutex);
        sqlite3BtreeEnter(pBt);
        pgsz = sqlite3BtreeGetPageSize(pBt);
        secdel = sqlite3BtreeSecureDelete(pBt, -1);
        lockmode = sqlite3PagerLockingMode(pPager, PAGER_LOCKINGMODE_QUERY);
        jsl = sqlite3PagerJournalSizeLimit(pPager, -2);
        av = sqlite3BtreeGetAutoVacuum(pBt);
        spill = sqlite3BtreeSetSpillSize(pBt, 0);
        sqlite3BtreeLeave(pBt);
        sqlite3_mutex_leave(db->mutex);
        fprintf(f, " %d %d %d %d %d %d %lld %d %d %d %lld %d %d %d %d %d\n",
                db->aDb[i].pSchema->file_format, mx, sqlite3BtreeSharable(pBt),
                pgsz, secdel, lockmode, (long long)jsl, av, spill, rcMmap, (long long)sz, db->aDb[i].safety_level,
                db->aDb[i].pSchema->cache_size, pPager->tempFile,
                pagerUseWal(pPager) && sqlite3WalHeapMemory(pPager->pWal),
                (pBt->pBt->btsFlags & BTS_PAGESIZE_FIXED)!=0);
      }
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

/* The listing of the statement's program, as text, then that of each
** trigger program it calls (in the order first called, breadth first),
** after a "sub NMEM NCSR" line. */
static char *listing(sqlite3_stmt *pStmt, int *pnOp){
  Vdbe *v = (Vdbe*)pStmt;
  char *z = 0;
  size_t n = 0;
  FILE *f = open_memstream(&z, &n);
  int i, k;
  SubProgram *aSub[200];
  int nSub = 0;
  Op *aOp = v->aOp;
  int nOp = v->nOp;
  for(k=-1; k<nSub; k++){
    if( k>=0 ){
      aOp = aSub[k]->aOp;
      nOp = aSub[k]->nOp;
      fprintf(f, "sub %d %d\n", aSub[k]->nMem, aSub[k]->nCsr);
    }
    for(i=0; i<nOp; i++){
      Op *pOp = &aOp[i];
      /* (A P4_VTAB shows the object's address: printed as "vtab".) */
      char *zP4 = pOp->p4type==P4_VTAB ? sqlite3_mprintf("vtab")
                                       : sqlite3VdbeDisplayP4(v->db, pOp);
      fprintf(f, "%s %d %d %d ", sqlite3OpcodeName(pOp->opcode),
              pOp->p1, pOp->p2, pOp->p3);
      hexOut(f, (const unsigned char*)zP4, zP4 ? (int)strlen(zP4) : 0);
      fprintf(f, " %x ", pOp->p5);
      hexOut(f, (const unsigned char*)pOp->zComment,
             pOp->zComment ? (int)strlen(pOp->zComment) : 0);
      fprintf(f, "\n");
      sqlite3_free(zP4);
      if( pOp->p4type==P4_SUBPROGRAM && nSub<200 ){
        int j;
        for(j=0; j<nSub && aSub[j]!=pOp->p4.pProgram; j++){}
        if( j==nSub ) aSub[nSub++] = pOp->p4.pProgram;
      }
    }
  }
  fclose(f);
  *pnOp = v->nOp;
  return z;
}

static void doStatement(sqlite3 *db, const char *zSql, int nSql){
  char *zBuf = 0, *zSnap;
  size_t nBuf = 0;
  FILE *pMem, *pOut = stdout;
  sqlite3_stmt *pStmt = 0;
  int rc, bFull = getenv("CODE_FULL")!=0;
  char *z, *zStart, *zCopy = sqlite3_mprintf("%.*s", nSql, zSql);
  int bSelect = 0;

  zSnap = snapshot(db);
  {
    FuncDef *pLike = sqlite3FindFunction(db, "like", 2, SQLITE_UTF8, 0);
    /* The connection flags the code generator and the pragmas read, and
    ** (step 8f) the connection settings pragmas report. */
    char *zF = sqlite3_mprintf("F %llx %d %d %d %d %d %d %d %lld %d %d %lld %lld\n",
        (unsigned long long)(db->flags & (SQLITE_FullColNames|SQLITE_ShortColNames
                                          |SQLITE_AutoIndex|SQLITE_ReverseOrder
                                          |SQLITE_WriteSchema|SQLITE_Defensive
                                          |SQLITE_CountRows|SQLITE_ForeignKeys
                                          |SQLITE_DeferFKs|SQLITE_RecTriggers
                                          |SQLITE_EnableTrigger|SQLITE_TrustedSchema
                                          |SQLITE_FullFSync|SQLITE_CkptFullFSync
                                          |SQLITE_CacheSpill|SQLITE_NullCallback
                                          |SQLITE_CellSizeCk|SQLITE_IgnoreChecks
                                          |SQLITE_LegacyAlter|SQLITE_QueryOnly
                                          |SQLITE_ReadUncommit|SQLITE_NoSchemaError)),
        pLike ? (pLike->funcFlags & SQLITE_FUNC_CONSTANT)!=0 : 1, ENC(db),
        db->autoCommit, db->temp_store, db->dfltLockMode, db->nAnalysisLimit,
        db->busyTimeout, (long long)db->szMmap,
        db->aLimit[SQLITE_LIMIT_WORKER_THREADS],
        db->xWalCallback==sqlite3WalDefaultHook ? SQLITE_PTR_TO_INT(db->pWalArg) : 0,
        (long long)sqlite3_soft_heap_limit64(-1), (long long)sqlite3_hard_heap_limit64(-1));
    char *zNew = sqlite3_mprintf("%s%s", zF, zSnap);
    sqlite3_free(zF);
    free(zSnap);
    zSnap = (char*)malloc(strlen(zNew)+1);
    strcpy(zSnap, zNew);
    sqlite3_free(zNew);
  }
  sqlite3_test_control(SQLITE_TESTCTRL_PRNG_SEED, 1, (sqlite3*)0);
  db->flags &= ~(u64)DEBUG_FLAGS;
  pMem = open_memstream(&zBuf, &nBuf);
  stdout = pMem;
  sqlite3TreeHarnessOn = 1;
  rc = sqlite3_prepare_v2(db, zCopy, -1, &pStmt, 0);
  sqlite3TreeHarnessOn = 0;
  fflush(pMem);
  stdout = pOut;

  zStart = zBuf;
  for(z=zBuf; z && (z = strstr(z, "[[[\n"))!=0; z += 4){
    if( z==zBuf || z[-1]=='\n' ) zStart = z+4;
  }
  /* Every statement is recorded (step 8 on): the port skips those whose
  ** code it does not generate yet. */
  (void)zStart;
  bSelect = 1;
  if( bSelect ){
    const char *zMsg = sqlite3_errmsg(db);
    int nOp = 0;
    char *zList = pStmt ? listing(pStmt, &nOp) : 0;
    printf("s "); hex((const unsigned char*)zCopy, (int)strlen(zCopy)); printf("\n");
    printf("%s", zSnap);
    printf("> %d %d ", rc, nOp);
    hex((const unsigned char*)zMsg, (int)strlen(zMsg));
    printf("\n");
    {
      int iDb;
      printf("G");
      for(iDb=0; iDb<db->nDb; iDb++){
        Schema *pS = db->aDb[iDb].pSchema;
        printf(" %d %d", pS ? pS->schema_cookie : 0, pS ? pS->iGeneration : 0);
      }
      printf("\n");
    }
    if( zList ){
      if( bFull ){
        char *e;
        for(z=zList; *z; z=e+1){
          e = strchr(z, '\n');
          printf("| %.*s\n", (int)(e-z), z);
        }
      }else{
        printf("p %016llx\n", (unsigned long long)fnvAdd(0xcbf29ce484222325ULL, zList, strlen(zList)));
      }
      free(zList);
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
      /* No OP_ReleaseReg: SQLITE_DEBUG builds emit it, release builds
      ** (which the port follows) do not. */
      sqlite3_test_control(SQLITE_TESTCTRL_OPTIMIZATIONS, db, SQLITE_ReleaseReg);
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
