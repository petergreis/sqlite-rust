/*
** Golden data for reading a schema (Phase 6 step 3): the objects C's
** DDL actions build from the rows of sqlite_schema.
**
** Runs the statements of a corpus (sql_corpus.py's format) one after
** another as tree_golden.c does (a fresh in-memory database for each test
** file).  After each statement whose effect changed what the schemas are
** read from -- the rows of each database's sqlite_schema, its sqlite_stat1
** rows, its size in pages -- it forgets every schema and reads them again
** (sqlite3ResetAllSchemasOfConnection, sqlite3Init) and prints:
**
**   R ID TYPE NAME TBL ROOTPAGE SQL    a schema row, the first time it is
**                                      seen (hex; N for NULL, - for empty)
**   A ID TBL IDX STAT                  a sqlite_stat1 row, likewise
**   L RC ERRMSG HASH NLINES            the result of sqlite3Init and a hash
**                                      of the schemas' picture
**   B I NAME HASBT FMT MXPAGE          for each database (NAME in hex)
**   r ID / a ID                        its rows, in rowid order
**
** The picture is printed by dumpSchema() below; crates/sqlite3/src/sql/
** schema_dump.rs prints the same from the port's structures.  With
** SCHEMA_FULL set in the environment, the picture is printed whole after
** each L line, its lines prefixed with "| ".
**
** The rows are read with writable_schema on (so that a corrupt schema can
** be read), the schemas with it off and SQLITE_TrustedSchema on.
**
** Usage: schema_golden CORPUS WORKDIR > schema.txt
** Build with the amalgamation patched by tree_patch.py, -DSQLITE_DEBUG.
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

#define DEBUG_FLAGS (SQLITE_VdbeListing|SQLITE_VdbeTrace|SQLITE_VdbeAddopTrace \
                     |SQLITE_SqlTrace|SQLITE_VdbeEQP|SQLITE_ParserTrace)

/* ---- the picture ------------------------------------------------------ */

static const char *nz(const char *z){ return z ? z : "-"; }

static void dumpTable(Table *t){
  int i;
  Index *x;
  FKey *f;
  Trigger *g;
  printf("T %s tnum=%u fl=%x ipk=%d ncol=%d nnv=%d rle=%d sz=%d kc=%d tt=%d ref=%d aco=%d\n",
    t->zName, t->tnum, t->tabFlags, t->iPKey, t->nCol, t->nNVCol,
    t->nRowLogEst, t->szTabRow, t->keyConf, t->eTabType, (int)t->nTabRef,
    IsOrdinaryTable(t) ? t->u.tab.addColOffset : 0);
  printf(" X");
  for(i=0; i<16; i++) printf(" %d", t->aHx[i]);
  printf("\n");
  for(i=0; i<t->nCol; i++){
    Column *c = &t->aCol[i];
    printf(" C %d %s|%s|%s nn=%d ct=%d af=%d sz=%d h=%d df=%d f=%x\n",
      i, c->zCnName, sqlite3ColumnType(c, "-"), nz(sqlite3ColumnColl(c)),
      c->notNull, c->eCType, c->affinity, c->szEst, c->hName, c->iDflt,
      c->colFlags);
  }
  printf(" DFLT\n");
  if( IsOrdinaryTable(t) && t->u.tab.pDfltList ){
    sqlite3TreeViewExprList(0, t->u.tab.pDfltList, 0, 0);
  }else{
    printf("-\n");
  }
  printf(" CHECK\n");
  if( t->pCheck ) sqlite3TreeViewExprList(0, t->pCheck, 0, 0); else printf("-\n");
  if( IsView(t) ){
    printf(" VIEW\n");
    if( t->u.view.pSelect ) sqlite3TreeViewSelect(0, t->u.view.pSelect, 0);
    else printf("-\n");
  }
  for(x=t->pIndex; x; x=x->pNext){
    printf(" I %s tab=%s tnum=%u nk=%d nc=%d oe=%d it=%d szr=%d u=%d unn=%d rs=%d"
           " cov=%d nss=%d st1=%d nq=%d akb=%d hv=%d he=%d cni=%llx\n",
      x->zName, x->pTable->zName, x->tnum, x->nKeyCol, x->nColumn, x->onError,
      x->idxType, x->szIdxRow, x->bUnordered, x->uniqNotNull, x->isResized,
      x->isCovering, x->noSkipScan, x->hasStat1, x->bNoQuery, x->bAscKeyBug,
      x->bHasVCol, x->bHasExpr, (unsigned long long)x->colNotIdxed);
    for(i=0; i<x->nColumn; i++){
      printf("  c %d %s %d\n", x->aiColumn[i], x->azColl[i], x->aSortOrder[i]);
    }
    printf("  rle");
    for(i=0; i<=x->nKeyCol; i++) printf(" %d", x->aiRowLogEst[i]);
    printf("\n");
    printf("  WHERE\n");
    if( x->pPartIdxWhere ) sqlite3TreeViewExpr(0, x->pPartIdxWhere, 0);
    else printf("-\n");
    printf("  EXPRS\n");
    if( x->aColExpr ) sqlite3TreeViewExprList(0, x->aColExpr, 0, 0);
    else printf("-\n");
  }
  if( IsOrdinaryTable(t) ){
    for(f=t->u.tab.pFKey; f; f=f->pNextFrom){
      printf(" F %s -> %s def=%d act=%d,%d", f->pFrom->zName, f->zTo,
        f->isDeferred, f->aAction[0], f->aAction[1]);
      for(i=0; i<f->nCol; i++){
        printf("%s%d:%s", i ? " " : " ", f->aCol[i].iFrom, nz(f->aCol[i].zCol));
      }
      printf("\n");
    }
  }
  printf(" TR");
  for(g=t->pTrigger; g; g=g->pNext) printf(" %s", g->zName);
  printf("\n");
}

static void dumpTrigger(sqlite3 *db, const char *zKey, Trigger *g){
  TriggerStep *st;
  printf("G %s %s tab=%s op=%d tm=%d ret=%d db=%d tdb=%d\n", zKey, g->zName,
    g->table, g->op, g->tr_tm, g->bReturning,
    sqlite3SchemaToIndex(db, g->pSchema), sqlite3SchemaToIndex(db, g->pTabSchema));
  printf(" WHEN\n");
  if( g->pWhen ) sqlite3TreeViewExpr(0, g->pWhen, 0); else printf("-\n");
  printf(" COLUMNS\n");
  if( g->pColumns ) sqlite3TreeViewIdList(0, g->pColumns, 0, 0); else printf("-\n");
  for(st=g->step_list; st; st=st->pNext){
    printf(" S op=%d oc=%d span=%s\n", st->op, st->orconf, nz(st->zSpan));
    if( st->pSrc ) sqlite3ShowSrcList(st->pSrc); else printf("-\n");
    if( st->pWhere ) sqlite3TreeViewExpr(0, st->pWhere, 0); else printf("-\n");
    if( st->pExprList ) sqlite3TreeViewExprList(0, st->pExprList, 0, 0);
    else printf("-\n");
    if( st->pIdList ) sqlite3TreeViewIdList(0, st->pIdList, 0, 0); else printf("-\n");
    if( st->pSelect ) sqlite3TreeViewSelect(0, st->pSelect, 0); else printf("-\n");
    if( st->pUpsert ) sqlite3TreeViewUpsert(0, st->pUpsert, 0); else printf("-\n");
  }
}

static void dumpSchema(sqlite3 *db, int iDb){
  Schema *p = db->aDb[iDb].pSchema;
  HashElem *e;
  printf("D %d %s\n", iDb, db->aDb[iDb].zDbSName);
  for(e=sqliteHashFirst(&p->tblHash); e; e=sqliteHashNext(e)){
    printf("K %s\n", (const char*)e->pKey);
    dumpTable((Table*)sqliteHashData(e));
  }
  for(e=sqliteHashFirst(&p->idxHash); e; e=sqliteHashNext(e)){
    Index *x = (Index*)sqliteHashData(e);
    printf("x %s %s\n", (const char*)e->pKey, x->pTable->zName);
  }
  for(e=sqliteHashFirst(&p->trigHash); e; e=sqliteHashNext(e)){
    dumpTrigger(db, (const char*)e->pKey, (Trigger*)sqliteHashData(e));
  }
  for(e=sqliteHashFirst(&p->fkeyHash); e; e=sqliteHashNext(e)){
    FKey *f;
    printf("k %s :", (const char*)e->pKey);
    for(f=(FKey*)sqliteHashData(e); f; f=f->pNextTo){
      int n = 0;
      FKey *q;
      for(q=f->pFrom->u.tab.pFKey; q && q!=f; q=q->pNextFrom) n++;
      printf(" %s/%d", f->pFrom->zName, n);
    }
    printf("\n");
  }
  printf("q %s\n", p->pSeqTab ? p->pSeqTab->zName : "-");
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

static char *zPrev = 0;   /* the last snapshot */

/* Read the schemas again if what they are read from changed. */
static void checkSchemas(sqlite3 *db){
  char *zSnap = 0, *zBuf = 0, *z;
  size_t nSnap = 0, nBuf = 0;
  FILE *f = open_memstream(&zSnap, &nSnap);
  FILE *pOut = stdout;
  u64 savedFlags = db->flags;
  u32 savedSC = db->mDbFlags & DBFLAG_SchemaChange;
  char *zErr = 0;
  int i, rc, nDb;
  int aFmt[SQLITE_MAX_ATTACHED+2];

  /* What each database's schema is read from. */
  db->flags = (db->flags & ~(u64)DEBUG_FLAGS) | SQLITE_WriteSchema | SQLITE_NoSchemaError;
  nDb = db->nDb;
  for(i=0; i<nDb; i++){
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
      fprintf(f, " %d\n", mx);
      zSql = sqlite3_mprintf(
          "SELECT type,name,tbl_name,rootpage,sql FROM \"%w\".%s ORDER BY rowid",
          zDb, i==1 ? "sqlite_temp_master" : "sqlite_master");
      readRows(db, zSql, f, 'r');
      sqlite3_free(zSql);
      zSql = sqlite3_mprintf("SELECT tbl,idx,stat FROM \"%w\".sqlite_stat1", zDb);
      readRows(db, zSql, f, 'a');
      sqlite3_free(zSql);
    }else{
      fprintf(f, " 0\n");
    }
  }
  fclose(f);
  db->flags = savedFlags;
  if( zPrev && strcmp(zPrev, zSnap)==0 ){
    free(zSnap);
    return;
  }

  /* Read the schemas again. */
  db->flags = (db->flags & ~(u64)(DEBUG_FLAGS|SQLITE_WriteSchema|SQLITE_NoSchemaError
                                  |SQLITE_Defensive|SQLITE_ResetDatabase))
              | SQLITE_TrustedSchema | SQLITE_DqsDDL;
  sqlite3_mutex_enter(db->mutex);
  sqlite3BtreeEnterAll(db);
  sqlite3ResetAllSchemasOfConnection(db);
  rc = sqlite3Init(db, &zErr);
  if( zErr ){
    char *zCopy = strdup(zErr);
    sqlite3DbFree(db, zErr);
    zErr = zCopy;
  }
  for(i=0; i<nDb && i<db->nDb; i++) aFmt[i] = db->aDb[i].pSchema->file_format;
  {
    u32 saved = sqlite3TreeTrace;
    sqlite3TreeTrace = 0x100000;  /* pointers print as 0 */
    f = open_memstream(&zBuf, &nBuf);
    stdout = f;
    for(i=0; i<db->nDb; i++) dumpSchema(db, i);
    fflush(f);
    stdout = pOut;
    fclose(f);
    sqlite3TreeTrace = saved;
  }
  sqlite3BtreeLeaveAll(db);
  sqlite3_mutex_leave(db->mutex);
  db->flags = savedFlags;
  db->mDbFlags |= savedSC;

  /* The rows, then the load. */
  {
    char *zOut = 0;
    size_t nOut = 0;
    FILE *g = open_memstream(&zOut, &nOut);
    for(z=zSnap; *z; ){
      char *e = strchr(z, '\n');
      int n = (int)(e - z);
      if( z[0]=='r' || z[0]=='a' ){
        int id = rowId(z[0]=='r' ? 'R' : 'A', z+2, n-2);
        fprintf(g, "%c %d\n", z[0], id);
      }else{
        int iDb, nb;
        char zName[400];
        int hasBt, mx;
        sscanf(z, "B %d %399s %d %d", &iDb, zName, &hasBt, &mx);
        fprintf(g, "B %d %s %d %d %d\n", iDb, zName, hasBt,
          iDb<db->nDb ? aFmt[iDb] : 0, mx);
        (void)nb;
      }
      z = e+1;
    }
    fclose(g);
    {
      u64 h = fnvAdd(0xcbf29ce484222325ULL, zBuf, nBuf);
      int nLine = 0;
      for(z=zBuf; z<zBuf+nBuf; z++) if( *z=='\n' ) nLine++;
      printf("L %d ", rc);
      hexOut(stdout, (const unsigned char*)zErr, zErr ? (int)strlen(zErr) : 0);
      printf(" %016llx %d\n", (unsigned long long)h, nLine);
    }
    if( getenv("SCHEMA_FULL") ){
      for(z=zBuf; z<zBuf+nBuf; ){
        char *e = memchr(z, '\n', zBuf+nBuf-z);
        e = e ? e+1 : zBuf+nBuf;
        printf("| %.*s", (int)(e-z), z);
        z = e;
      }
    }
    fwrite(zOut, 1, nOut, stdout);
    free(zOut);
  }
  free(zErr);
  free(zBuf);
  free(zPrev);
  zPrev = zSnap;
}

static int progressCb(void *p){
  int *pn = (int*)p;
  return ++(*pn) > 2000;
}

static void doStatement(sqlite3 *db, const char *zSql, int nSql){
  sqlite3_stmt *pStmt = 0;
  char *zCopy = sqlite3_mprintf("%.*s", nSql, zSql);
  db->flags &= ~(u64)DEBUG_FLAGS;
  if( sqlite3_prepare_v2(db, zCopy, -1, &pStmt, 0)==SQLITE_OK && pStmt ){
    int n = 0;
    sqlite3_progress_handler(db, 100, progressCb, &n);
    while( sqlite3_step(pStmt)==SQLITE_ROW ){}
    sqlite3_finalize(pStmt);
    sqlite3_progress_handler(db, 0, 0, 0);
  }
  sqlite3_free(zCopy);
  checkSchemas(db);
}

int main(int argc, char **argv){
  FILE *in;
  static char zLine[20000], zBlock[10000];
  sqlite3 *db = 0;
  if( argc!=3 ){ fprintf(stderr, "usage: %s CORPUS WORKDIR\n", argv[0]); return 1; }
  if( chdir(argv[2]) ){ perror(argv[2]); return 1; }
  in = fopen(argv[1], "r");
  while( fgets(zLine, sizeof(zLine), in) ){
    int n, i, iStart = 0;
    if( zLine[0]=='#' ){
      if( db ) sqlite3_close_v2(db);
      sqlite3_open(":memory:", &db);
      free(zPrev);
      zPrev = 0;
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
