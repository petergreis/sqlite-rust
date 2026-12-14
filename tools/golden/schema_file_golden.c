/*
** Golden data for reading a schema from the database file (Phase 6 step
** 3b): sqlite3InitOne's header checks and its reads of sqlite_schema and
** sqlite_stat1 through the b-tree.
**
** Builds a few databases (page size 512) in OUTDIR, then, for each
** scenario (a main database and maybe an attached one) and each variant
** (the files as built, or with bytes changed: header fields, or random
** damage), reads the schemas into a fresh connection and prints
**
**   F NAME MAIN AUX LIMIT             a scenario (AUX is - for none;
**                                     LIMIT is SQLITE_LIMIT_SCHEMA, or -1)
**   V PATCHES                         a variant: comma-separated
**                                     FILE@OFFSET=BYTE (FILE m or a), or -
**   L RC ERRMSG HASH NLINES           sqlite3Init's result and a hash of
**                                     the picture (schema_golden.c's, then
**                                     an M line per database and an E line)
**
** or "L skip" when the scenario cannot be set up.  The main database is
** changed before it is opened.  An attached one is attached as built,
** then the schemas are forgotten, the file changed (with its change
** counter moved on, so the pager drops its cache) and the schemas read
** again.  With SCHEMA_FULL set, each picture is printed after its L line,
** its lines prefixed with "| ".
**
** Usage: schema_file_golden OUTDIR WORKDIR > schema_file.txt
** Build as schema_golden.c is built.
*/
#include "sqlite3.c"
#include <stdio.h>
#include <fcntl.h>
#include <unistd.h>

static u64 fnvAdd(u64 h, const char *z, size_t n){
  size_t i;
  for(i=0; i<n; i++){ h ^= (unsigned char)z[i]; h *= 0x100000001b3ULL; }
  return h;
}

/* ---- the picture (as in schema_golden.c) ------------------------------ */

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
        printf(" %d:%s", f->aCol[i].iFrom, nz(f->aCol[i].zCol));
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

/* What sqlite3InitOne read from the file. */
static void dumpMeta(sqlite3 *db){
  int i;
  for(i=0; i<db->nDb; i++){
    Schema *p = db->aDb[i].pSchema;
    printf("M %d cookie=%d fmt=%d enc=%d cache=%d loaded=%d\n", i,
      p->schema_cookie, p->file_format, p->enc, p->cache_size,
      DbHasProperty(db, i, DB_SchemaLoaded) ? 1 : 0);
  }
  printf("E enc=%d legacy=%d\n", ENC(db), (db->flags & SQLITE_LegacyFileFmt)!=0);
}

/* ---- databases and variants ------------------------------------------- */

static const char *zOut;     /* where the databases are built */
static const char *zWork;    /* where the variants are made */

static void build(const char *zName, const char *zSql){
  sqlite3 *db;
  char *zPath = sqlite3_mprintf("%s/%s", zOut, zName);
  char *zErr = 0;
  unlink(zPath);
  sqlite3_open(zPath, &db);
  if( zSql && sqlite3_exec(db, zSql, 0, 0, &zErr) ){
    fprintf(stderr, "%s: %s\n", zName, zErr);
    exit(1);
  }
  sqlite3_close(db);
  sqlite3_free(zPath);
}

static unsigned char *readFile(const char *zPath, int *pn){
  FILE *f = fopen(zPath, "rb");
  unsigned char *a;
  long n;
  fseek(f, 0, SEEK_END);
  n = ftell(f);
  fseek(f, 0, SEEK_SET);
  a = malloc(n+1);
  if( n ) fread(a, 1, n, f);
  fclose(f);
  *pn = (int)n;
  return a;
}

static void writeFile(const char *zPath, const unsigned char *a, int n){
  FILE *f = fopen(zPath, "wb");
  if( n ) fwrite(a, 1, n, f);
  fclose(f);
}

typedef struct Patch Patch;
struct Patch { int iOff; unsigned char v; };

/* Apply the patches to a, and move the change counter on if there are any;
** append them to the printed list zList (FILE letter c). */
static int applyPatches(unsigned char *a, int n, Patch *aP, int nP, char c,
                        char *zList, int bBump){
  int i, k = (int)strlen(zList);
  for(i=0; i<nP; i++){
    if( aP[i].iOff>=n ) continue;
    a[aP[i].iOff] = aP[i].v;
    k += sprintf(zList+k, "%s%c@%d=%d", k ? "," : "", c, aP[i].iOff, aP[i].v);
  }
  if( bBump && nP>0 && n>=100 ){
    u32 x = ((u32)a[24]<<24) | (a[25]<<16) | (a[26]<<8) | a[27];
    int bSize = 0;
    x++;
    for(i=0; i<4; i++){
      a[24+i] = (unsigned char)(x >> (24-8*i));
      k += sprintf(zList+k, ",%c@%d=%d", c, 24+i, a[24+i]);
    }
    /* A changed page count in the header stays valid: the version it is
    ** valid for moves on with the change counter. */
    for(i=0; i<nP; i++) if( aP[i].iOff>=28 && aP[i].iOff<32 ) bSize = 1;
    for(i=0; bSize && i<4; i++){
      a[92+i] = a[24+i];
      k += sprintf(zList+k, ",%c@%d=%d", c, 92+i, a[92+i]);
    }
  }
  return k;
}

static u32 rngState = 12345;
static u32 rng(void){ rngState = rngState*1103515245 + 12345; return (rngState>>8) & 0xffffff; }

static int iLimit = -1;   /* SQLITE_LIMIT_SCHEMA for the scenario, or -1 */

static void runVariant(const char *zMain, const char *zAux,
                       Patch *aM, int nM, Patch *aA, int nA){
  char zList[4000];
  char *zPM = sqlite3_mprintf("%s/v.db", zWork);
  char *zPA = sqlite3_mprintf("%s/v-aux.db", zWork);
  char *zSrc;
  unsigned char *a;
  int n, rc;
  sqlite3 *db;
  char *zErr = 0;
  char *zBuf = 0;
  size_t nBuf = 0;
  FILE *f, *pOut = stdout;

  zList[0] = 0;
  zSrc = sqlite3_mprintf("%s/%s", zOut, zMain);
  a = readFile(zSrc, &n);
  applyPatches(a, n, aM, nM, 'm', zList, 1);
  writeFile(zPM, a, n);
  free(a);
  sqlite3_free(zSrc);
  if( zAux ){
    zSrc = sqlite3_mprintf("%s/%s", zOut, zAux);
    a = readFile(zSrc, &n);
    writeFile(zPA, a, n);
    sqlite3_free(zSrc);
  }
  sqlite3_open(zPM, &db);
  if( zAux ){
    char *zSql = sqlite3_mprintf("ATTACH '%q' AS aux", zPA);
    rc = sqlite3_exec(db, zSql, 0, 0, 0);
    sqlite3_free(zSql);
    if( rc ){
      free(a);
      printf("V %s\nL skip\n", zList[0] ? zList : "-");
      sqlite3_close(db);
      goto done;
    }
    /* Change the attached file under the connection. */
    applyPatches(a, n, aA, nA, 'a', zList, 1);
    {
      int fd = open(zPA, O_WRONLY);
      pwrite(fd, a, n, 0);
      close(fd);
    }
    free(a);
  }
  printf("V %s\n", zList[0] ? zList : "-");
  if( iLimit>=0 ) sqlite3_limit(db, SQLITE_LIMIT_SCHEMA, iLimit);
  sqlite3_mutex_enter(db->mutex);
  sqlite3BtreeEnterAll(db);
  sqlite3ResetAllSchemasOfConnection(db);
  rc = sqlite3Init(db, &zErr);
  {
    u32 saved = sqlite3TreeTrace;
    int i;
    sqlite3TreeTrace = 0x100000;
    f = open_memstream(&zBuf, &nBuf);
    stdout = f;
    for(i=0; i<db->nDb; i++) dumpSchema(db, i);
    dumpMeta(db);
    fflush(f);
    stdout = pOut;
    fclose(f);
    sqlite3TreeTrace = saved;
  }
  printf("L %d ", rc);
  if( zErr==0 ) printf("N");
  else if( zErr[0]==0 ) printf("-");
  else{ char *z; for(z=zErr; *z; z++) printf("%02x", (unsigned char)*z); }
  {
    u64 h = fnvAdd(0xcbf29ce484222325ULL, zBuf, nBuf);
    int nLine = 0;
    char *z;
    for(z=zBuf; z<zBuf+nBuf; z++) if( *z=='\n' ) nLine++;
    printf(" %016llx %d\n", (unsigned long long)h, nLine);
    if( getenv("SCHEMA_FULL") ){
      for(z=zBuf; z<zBuf+nBuf; ){
        char *e = memchr(z, '\n', zBuf+nBuf-z);
        e = e ? e+1 : zBuf+nBuf;
        printf("| %.*s", (int)(e-z), z);
        z = e;
      }
    }
  }
  sqlite3DbFree(db, zErr);
  sqlite3BtreeLeaveAll(db);
  sqlite3_mutex_leave(db->mutex);
  sqlite3_close(db);
  free(zBuf);
done:
  sqlite3_free(zPM);
  sqlite3_free(zPA);
}

static int fileSize(const char *zName){
  char *zPath = sqlite3_mprintf("%s/%s", zOut, zName);
  int n;
  free(readFile(zPath, &n));
  sqlite3_free(zPath);
  return n;
}

/* Every variant of one scenario. */
#define VARIANT(P, N) \
  if( zAux ) runVariant(zMain, zAux, 0, 0, P, N); else runVariant(zMain, 0, P, N, 0, 0)

static void scenario(const char *zName, const char *zMain, const char *zAux, int lim){
  Patch p[4];
  int i, k, n, nPage;
  static const int aFmt[] = {0, 1, 3, 5};
  static const int aEnc[] = {0, 1, 2, 3, 5, 7};
  iLimit = lim;
  printf("F %s %s %s %d\n", zName, zMain, zAux ? zAux : "-", lim);
  runVariant(zMain, zAux, 0, 0, 0, 0);
  n = fileSize(zAux ? zAux : zMain);
  if( n<100 ){ iLimit = -1; return; }
  nPage = n/512;
  /* not a database (the header string) */
  p[0].iOff = 0; p[0].v = 'X';
  VARIANT(p, 1);
  /* the page count in the header: one and two pages short */
  for(i=1; i<=2 && nPage-i>1; i++){
    p[0].iOff = 28; p[0].v = 0; p[1].iOff = 29; p[1].v = 0;
    p[2].iOff = 30; p[2].v = (unsigned char)((nPage-i)>>8); p[3].iOff = 31; p[3].v = (unsigned char)(nPage-i);
    VARIANT(p, 4);
  }
  for(i=0; i<4; i++){                      /* file format */
    p[0].iOff = 47; p[0].v = (unsigned char)aFmt[i];
    if( zAux ) runVariant(zMain, zAux, 0, 0, p, 1);
    else runVariant(zMain, 0, p, 1, 0, 0);
  }
  for(i=0; i<6; i++){                      /* text encoding */
    p[0].iOff = 59; p[0].v = (unsigned char)aEnc[i];
    if( zAux ) runVariant(zMain, zAux, 0, 0, p, 1);
    else runVariant(zMain, 0, p, 1, 0, 0);
  }
  /* schema cookie, default cache size (positive, negative, zero) */
  p[0].iOff = 43; p[0].v = 77;
  if( zAux ) runVariant(zMain, zAux, 0, 0, p, 1); else runVariant(zMain, 0, p, 1, 0, 0);
  p[0].iOff = 48; p[0].v = 0; p[1].iOff = 49; p[1].v = 0; p[2].iOff = 50; p[2].v = 1; p[3].iOff = 51; p[3].v = 44;
  if( zAux ) runVariant(zMain, zAux, 0, 0, p, 4); else runVariant(zMain, 0, p, 4, 0, 0);
  p[0].v = 255; p[1].v = 255; p[2].v = 255; p[3].v = 6;
  if( zAux ) runVariant(zMain, zAux, 0, 0, p, 4); else runVariant(zMain, 0, p, 4, 0, 0);
  p[0].v = 0; p[1].v = 0; p[2].v = 0; p[3].v = 0;
  if( zAux ) runVariant(zMain, zAux, 0, 0, p, 4); else runVariant(zMain, 0, p, 4, 0, 0);
  /* random damage after the header, in the first 16 pages */
  for(k=0; k<24; k++){
    int nP = 1 + rng()%3;
    int lim = n < 16*512 ? n : 16*512;
    if( lim<=100 ) break;
    for(i=0; i<nP; i++){
      p[i].iOff = 100 + rng()%(lim-100);
      p[i].v = (unsigned char)rng();
    }
    if( zAux ) runVariant(zMain, zAux, 0, 0, p, nP);
    else runVariant(zMain, 0, p, nP, 0, 0);
  }
  iLimit = -1;
}

#define PS "PRAGMA page_size=512;"

int main(int argc, char **argv){
  char *zBig;
  int i;
  if( argc!=3 ){ fprintf(stderr, "usage: %s OUTDIR WORKDIR\n", argv[0]); return 1; }
  zOut = argv[1];
  zWork = argv[2];

  build("shapes.db", PS
    "CREATE TABLE t1(a INTEGER PRIMARY KEY AUTOINCREMENT, b TEXT DEFAULT 'x''y' COLLATE nocase, c REAL DEFAULT -1.5, d DEFAULT true, e AS (a+1), f CHECK(f>0) REFERENCES t2(x) ON DELETE CASCADE, UNIQUE(b COLLATE nocase, c DESC), FOREIGN KEY(c,d) REFERENCES t2(x,y));"
    "CREATE TABLE t2(x, y, z, PRIMARY KEY(x DESC, y), CHECK(x<>y), UNIQUE(z, x)) WITHOUT ROWID;"
    "CREATE TABLE t3(p INT NOT NULL, q TEXT UNIQUE ON CONFLICT IGNORE, r ANY) STRICT;"
    "CREATE INDEX i1 ON t1(b, c COLLATE rtrim DESC) WHERE a>10;"
    "CREATE INDEX i3 ON t1(a+b, lower(b));"
    "CREATE VIEW v1(x, y) AS SELECT a, b FROM t1 UNION ALL SELECT x, y FROM t2;"
    "CREATE TRIGGER tr1 AFTER UPDATE OF b ON t1 WHEN new.a>0 BEGIN INSERT INTO t2(x,y) VALUES(new.a, old.b) ON CONFLICT DO NOTHING; UPDATE t2 SET z=z+1 FROM t3 WHERE x=new.a; DELETE FROM t2 WHERE x=old.a; END;"
    "INSERT INTO t1(b,c,d,f) VALUES('a',1,2,3),('b',2,3,4);"
    "ANALYZE;"
    "INSERT INTO sqlite_stat1 VALUES('t1','i1','1000 10 3 sz=40 unordered noskipscan'),('t1',NULL,'5000 sz=12'),('t2','t2','20 2 1'),('t1','nosuch','1'),('t3', NULL, 7.5),('t3','sqlite_autoindex_t3_1',X'3420310a');");
  build("seq.db", PS
    "CREATE TABLE t1(a INTEGER PRIMARY KEY AUTOINCREMENT, b);"
    "CREATE TABLE t2(a INTEGER PRIMARY KEY AUTOINCREMENT, b, c, d, UNIQUE(b,c), UNIQUE(c,b), UNIQUE(d) ON CONFLICT REPLACE, UNIQUE(c) ON CONFLICT REPLACE);"
    "CREATE TABLE t5(a, b, c, PRIMARY KEY(b, a)) WITHOUT ROWID; CREATE INDEX i5 ON t5(c, a); CREATE INDEX i6 ON t5(a DESC, c);"
    "CREATE TABLE t11(a INTEGER, b, PRIMARY KEY(a DESC)) WITHOUT ROWID;"
    "INSERT INTO t1(b) VALUES(1),(2);");
  build("u16le.db", "PRAGMA encoding='UTF-16le';" PS
    "CREATE TABLE \"t\xc3\xa9\"(\"\xc3\xa0\" TEXT DEFAULT '\xe2\x82\xac', b CHECK(b<>'\xf0\x9f\x98\x80'));"
    "CREATE INDEX \"i\xc3\xa9\" ON \"t\xc3\xa9\"(b);"
    "CREATE VIEW v AS SELECT * FROM \"t\xc3\xa9\";"
    "CREATE TRIGGER r AFTER INSERT ON \"t\xc3\xa9\" BEGIN SELECT '\xc3\xbc'; END;"
    "INSERT INTO \"t\xc3\xa9\" VALUES('x','y'); ANALYZE;");
  build("u16be.db", "PRAGMA encoding='UTF-16be';" PS
    "CREATE TABLE t(a PRIMARY KEY, b UNIQUE); CREATE INDEX i ON t(b, a); ANALYZE;");
  {
    sqlite3_str *s = sqlite3_str_new(0);
    sqlite3_str_appendall(s, PS);
    for(i=0; i<40; i++){
      int j;
      sqlite3_str_appendf(s, "CREATE TABLE big%d(", i);
      for(j=0; j<(i%5)*15+1; j++) sqlite3_str_appendf(s, "%sc%d INT DEFAULT %d", j ? "," : "", j, j);
      sqlite3_str_appendf(s, ");");
      if( i%4==0 ) sqlite3_str_appendf(s, "CREATE INDEX bigi%d ON big%d(c0);", i, i);
    }
    zBig = sqlite3_str_finish(s);
    build("big.db", zBig);
    sqlite3_free(zBig);
  }
  build("auxdb.db", PS
    "CREATE TABLE t1(a PRIMARY KEY, b REFERENCES t1); CREATE INDEX ai ON t1(b);"
    "CREATE TRIGGER at AFTER INSERT ON t1 BEGIN DELETE FROM t1 WHERE a<0; END;"
    "ANALYZE; INSERT INTO sqlite_stat1 VALUES('t1','ai','9 3');");
  build("empty.db", 0);
  build("stat.db", PS
    "CREATE TABLE t(a, b); CREATE INDEX i ON t(a);"
    "CREATE TABLE xstat(idx, extra, stat, tbl);"
    "INSERT INTO xstat VALUES('i', 1, '50 5', 't'), (NULL, 2, '77', 't');"
    "PRAGMA writable_schema=ON;"
    "UPDATE sqlite_schema SET name='sqlite_stat1', tbl_name='sqlite_stat1',"
    " sql='CREATE TABLE sqlite_stat1(idx, extra, stat, tbl)' WHERE name='xstat';");
  build("stat2.db", PS
    "CREATE TABLE t(a, b); CREATE INDEX i ON t(a);"
    "CREATE TABLE xstat(tbl, idx);"
    "INSERT INTO xstat VALUES('t', 'i');"
    "PRAGMA writable_schema=ON;"
    "UPDATE sqlite_schema SET name='sqlite_stat1', tbl_name='sqlite_stat1',"
    " sql='CREATE TABLE sqlite_stat1(tbl, idx)' WHERE name='xstat';");

  scenario("shapes", "shapes.db", 0, -1);
  scenario("seq", "seq.db", 0, -1);
  scenario("u16le", "u16le.db", 0, -1);
  scenario("u16be", "u16be.db", 0, -1);
  scenario("big", "big.db", 0, -1);
  scenario("empty", "empty.db", 0, -1);
  scenario("stat", "stat.db", 0, -1);
  scenario("stat2", "stat2.db", 0, -1);
  scenario("shapes+aux", "shapes.db", "auxdb.db", -1);
  scenario("big+aux", "big.db", "auxdb.db", -1);
  scenario("empty+aux", "empty.db", "auxdb.db", -1);
  scenario("big-limit", "big.db", 0, 30);
  scenario("shapes-limit", "shapes.db", 0, 12);
  return 0;
}
