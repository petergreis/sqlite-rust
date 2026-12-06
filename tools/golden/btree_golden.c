/*
** Golden data for the b-tree read path (btree.c).
**
** Built against the SQLite amalgamation (#include "sqlite3.c") so that
** the internal b-tree API (sqlite3BtreeFirst, sqlite3BtreeTableMoveto,
** saveCursorPosition, ...) can be called directly.
**
** Two modes:
**
**   btree_golden gen DIR
**       writes the test databases into DIR (deterministic content).
**
**   btree_golden walk SCRATCH DB...
**       copies each database (and its -wal file, if any) into SCRATCH,
**       opens the copy and walks every b-tree in it with C cursors,
**       printing what each operation returns.  The Rust test performs the
**       same operations in the same order and must print the same lines.
**
** For every b-tree the walk prints (see walkTree):
**   tree <root> <intkey>
**   first <rc> <empty>
**   e ...         one line per entry, forward (key, payload size, hash,
**                 file offset, bytes on the page, row-count estimate)
**   last / p ...  the keys again, backwards
**   count <rc> <n>
**   s/x ...       table / index seeks, each followed by a Next
**   r ...         save + restore of the cursor position
**   o ...         partial payload reads through overflow chains
*/
#include "sqlite3.c"
#include <unistd.h>
#include <fcntl.h>
#include <sys/stat.h>

static unsigned long long rngState;
static unsigned rnd(void){
  rngState ^= rngState << 13; rngState ^= rngState >> 7; rngState ^= rngState << 17;
  return (unsigned)(rngState >> 11);
}
static unsigned rndN(unsigned n){ return rnd() % n; }

static unsigned long long fnv(const unsigned char *a, long n){
  unsigned long long h = 0xcbf29ce484222325ULL;
  long i;
  for(i=0; i<n; i++){ h ^= a[i]; h *= 0x100000001b3ULL; }
  return h;
}

static void check(int rc, sqlite3 *db, const char *zWhat){
  if( rc!=SQLITE_OK && rc!=SQLITE_DONE && rc!=SQLITE_ROW ){
    fprintf(stderr, "%s: %d %s\n", zWhat, rc, db ? sqlite3_errmsg(db) : "");
    exit(1);
  }
}
static void exec(sqlite3 *db, const char *z){
  check(sqlite3_exec(db, z, 0, 0, 0), db, z);
}

/* ------------------------------------------------------------------ */
/* Generating the databases                                            */
/* ------------------------------------------------------------------ */

static void randText(char *z, int n){
  int i;
  for(i=0; i<n; i++) z[i] = "abcdefghij klmnopqrstuvwxyzABC"[rndN(30)];
  z[n] = 0;
}

/* Fill the standard schema.  nRow rows; pOvfl percent of the blobs are
** large (up to mxBlob bytes). */
static void fill(sqlite3 *db, int nRow, int pOvfl, int mxBlob){
  sqlite3_stmt *pIns, *pIns2;
  char zText[300];
  unsigned char *aBlob = malloc(mxBlob+1);
  int i;
  sqlite3_int64 iRow = 0;
  exec(db,
    "CREATE TABLE t1(a INTEGER PRIMARY KEY, b TEXT, c BLOB, d INT);"
    "CREATE INDEX i1 ON t1(b);"
    "CREATE INDEX i2 ON t1(d, b);"
    "CREATE TABLE t2(k TEXT PRIMARY KEY, v BLOB, n INT) WITHOUT ROWID;"
    "CREATE TABLE t3(x);"
    "BEGIN;"
  );
  check(sqlite3_prepare_v2(db, "INSERT INTO t1 VALUES(?,?,?,?)", -1, &pIns, 0),
        db, "prep");
  check(sqlite3_prepare_v2(db, "INSERT OR IGNORE INTO t2 VALUES(?,?,?)", -1,
        &pIns2, 0), db, "prep2");
  for(i=0; i<nRow; i++){
    int nText = rndN(8)==0 ? 100 + rndN(150) : rndN(40);
    int nBlob = rndN(100)<pOvfl ? 200 + rndN(mxBlob-200) : rndN(60);
    int j;
    iRow += 1 + rndN(5);
    randText(zText, nText);
    for(j=0; j<nBlob; j++) aBlob[j] = (unsigned char)rnd();
    sqlite3_bind_int64(pIns, 1, iRow);
    if( rndN(20)==0 ) sqlite3_bind_null(pIns, 2);
    else sqlite3_bind_text(pIns, 2, zText, nText, SQLITE_TRANSIENT);
    sqlite3_bind_blob(pIns, 3, aBlob, nBlob, SQLITE_TRANSIENT);
    sqlite3_bind_int64(pIns, 4, (sqlite3_int64)rndN(50) - 10
                                  + (rndN(10)==0 ? (sqlite3_int64)rnd()<<20 : 0));
    check(sqlite3_step(pIns), db, "ins");
    sqlite3_reset(pIns);
    if( i%3==0 ){
      sqlite3_bind_text(pIns2, 1, zText, nText, SQLITE_TRANSIENT);
      sqlite3_bind_blob(pIns2, 2, aBlob, nBlob/2, SQLITE_TRANSIENT);
      sqlite3_bind_int(pIns2, 3, i);
      check(sqlite3_step(pIns2), db, "ins2");
      sqlite3_reset(pIns2);
    }
  }
  /* Rowids that need long varints, and negative ones. */
  exec(db,
    "INSERT INTO t1 VALUES(-1, 'neg', x'00', 0);"
    "INSERT INTO t1 VALUES(-9223372036854775808, 'min', x'01', 1);"
    "INSERT INTO t1 VALUES(9223372036854775807, 'max', x'02', 2);"
    "INSERT INTO t1 VALUES(72057594037927936, 'big', x'03', 3);"
    "INSERT INTO t1 VALUES(4294967296, 'mid', zeroblob(5000), 4);"
  );
  /* Leave some free pages. */
  exec(db, "DELETE FROM t1 WHERE a%7=3; COMMIT;");
  sqlite3_finalize(pIns);
  sqlite3_finalize(pIns2);
  free(aBlob);
}

/* Rows whose payloads sit on the size boundaries of the cell format: the
** largest payload kept whole on a page (maxLocal for index cells, maxLeaf
** for table cells), the payload sizes whose on-page part is exactly that
** large, and 127 bytes (the largest size with a one-byte header). */
static void sweep(sqlite3 *db, int U){
  int maxLocal = (U-12)*64/255 - 23;
  int maxLeaf = U - 35;
  int aTarget[5];
  int i, d;
  sqlite3_stmt *pIns;
  unsigned char *a = malloc(3*U);
  aTarget[0] = maxLeaf; aTarget[1] = maxLeaf + U - 4;
  aTarget[2] = maxLocal; aTarget[3] = maxLocal + U - 4; aTarget[4] = 127;
  exec(db, "CREATE TABLE t4(a INTEGER PRIMARY KEY, b BLOB);"
           "CREATE INDEX i4 ON t4(b); BEGIN;");
  check(sqlite3_prepare_v2(db, "INSERT INTO t4(b) VALUES(?)", -1, &pIns, 0),
        db, "prep4");
  for(i=0; i<5; i++){
    for(d=-4; d<=2; d++){
      int n = aTarget[i] + d, j;
      for(j=0; j<n; j++) a[j] = (unsigned char)rnd();
      sqlite3_bind_blob(pIns, 1, a, n, SQLITE_TRANSIENT);
      check(sqlite3_step(pIns), db, "ins4");
      sqlite3_reset(pIns);
    }
  }
  sqlite3_finalize(pIns);
  exec(db, "COMMIT;");
  free(a);
}

/* Overwrite 4 bytes of the database header. */
static void patch4(const char *zDir, const char *zName, int iOff, unsigned v){
  char zPath[600];
  unsigned char a[4];
  int fd;
  sqlite3_snprintf(sizeof(zPath), zPath, "%s/%s", zDir, zName);
  a[0] = v>>24; a[1] = v>>16; a[2] = v>>8; a[3] = v;
  fd = open(zPath, O_WRONLY);
  if( fd<0 || pwrite(fd, a, 4, iOff)!=4 ){ perror(zPath); exit(1); }
  close(fd);
}

static sqlite3 *genOpen(const char *zDir, const char *zName){
  char zPath[600];
  sqlite3 *db;
  sqlite3_snprintf(sizeof(zPath), zPath, "%s/%s", zDir, zName);
  unlink(zPath);
  check(sqlite3_open(zPath, &db), 0, zPath);
  return db;
}

static void gen(const char *zDir){
  sqlite3 *db;

  /* WAL salts come from the PRNG: seed it so the files are reproducible. */
  sqlite3_test_control(SQLITE_TESTCTRL_PRNG_SEED, 0x5eed, (sqlite3*)0);
  sqlite3_randomness(0, 0);

  rngState = 0x2545F4914F6CDD1DULL;
  db = genOpen(zDir, "p4096.db");
  exec(db, "PRAGMA page_size=4096;");
  fill(db, 500, 5, 9000);
  sweep(db, 4096);
  sqlite3_close(db);

  rngState = 0x1234567887654321ULL;
  db = genOpen(zDir, "p512_av.db");
  exec(db, "PRAGMA page_size=512; PRAGMA auto_vacuum=FULL;");
  fill(db, 300, 15, 3000);
  sweep(db, 512);
  sqlite3_close(db);

  rngState = 0x0badc0ffee123457ULL;
  db = genOpen(zDir, "p8192_res_incr.db");
  {
    int n = 40;
    exec(db, "PRAGMA page_size=8192; PRAGMA auto_vacuum=INCREMENTAL;");
    check(sqlite3_file_control(db, "main", SQLITE_FCNTL_RESERVE_BYTES, &n),
          db, "reserve");
  }
  fill(db, 250, 10, 20000);
  sqlite3_close(db);

  rngState = 0x00000000deadbeefULL;
  db = genOpen(zDir, "p1024_wal.db");
  exec(db, "PRAGMA page_size=1024; PRAGMA journal_mode=WAL;");
  fill(db, 200, 10, 4000);
  sweep(db, 1024);
  sqlite3_db_config(db, SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, 1, 0);
  exec(db,
    "PRAGMA wal_checkpoint(TRUNCATE);"
    "PRAGMA wal_autocheckpoint=0;"
    "DELETE FROM t1 WHERE a%5=1;"
    "INSERT INTO t1 SELECT a+100000, b||'w', c, d FROM t1 WHERE a%3=0;"
    "UPDATE t2 SET v=CAST(printf('%.*c', 1500, char(65+n%26)) AS BLOB) WHERE n%4=0;"
  );
  sqlite3_close(db);

  rngState = 0x5555aaaa5555aaaaULL;
  db = genOpen(zDir, "p65536.db");
  exec(db, "PRAGMA page_size=65536;");
  exec(db,
    "CREATE TABLE t(a INTEGER PRIMARY KEY, b);"
    "CREATE INDEX ti ON t(b);"
    "WITH RECURSIVE c(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM c WHERE i<200)"
    " INSERT INTO t SELECT i*i, printf('%.*c', i%50, 'x') FROM c;"
    "INSERT INTO t VALUES(1000000, zeroblob(70000));"
  );
  sqlite3_close(db);

  /* A file as written by SQLite before 3.7.0: the "version-valid-for"
  ** number (offset 92) does not match the change counter, so the page
  ** count in the header (offset 28) must be ignored. */
  rngState = 0x0123456789abcdefULL;
  db = genOpen(zDir, "legacy.db");
  exec(db, "PRAGMA page_size=1024;");
  fill(db, 60, 10, 2000);
  sqlite3_close(db);
  patch4(zDir, "legacy.db", 92, 0);
  patch4(zDir, "legacy.db", 28, 3);

  /* A page count larger than the file: corrupt. */
  db = genOpen(zDir, "badcount.db");
  exec(db, "PRAGMA page_size=1024; CREATE TABLE t(x); INSERT INTO t VALUES(1);");
  sqlite3_close(db);
  patch4(zDir, "badcount.db", 28, 1000);
}

/* ------------------------------------------------------------------ */
/* Walking                                                             */
/* ------------------------------------------------------------------ */

static sqlite3 *gDb;
static KeyInfo *gKeyInfo;

static void copyFile(const char *zFrom, const char *zTo){
  int fd = open(zFrom, O_RDONLY);
  int fd2;
  struct stat st;
  unsigned char *a;
  if( fd<0 ) return;
  fstat(fd, &st);
  a = malloc(st.st_size+1);
  if( read(fd, a, st.st_size)!=st.st_size ){ perror("read"); exit(1); }
  close(fd);
  unlink(zTo);
  fd2 = open(zTo, O_CREAT|O_WRONLY|O_TRUNC, 0644);
  if( write(fd2, a, st.st_size)!=st.st_size ){ perror("write"); exit(1); }
  close(fd2);
  free(a);
}

/* The keys seen on the forward walk, for seeks. */
static i64 *aKey;
static unsigned char **apRec;
static int *anRec;
static int nKey;

static void printEntry(Btree *p, BtCursor *pCur, int intKey, int n){
  u32 nPayload = sqlite3BtreePayloadSize(pCur);
  unsigned char *a = malloc(nPayload+1);
  u32 nLocal;
  int rc = sqlite3BtreePayload(pCur, 0, nPayload, a);
  (void)sqlite3BtreePayloadFetch(pCur, &nLocal);
  if( intKey ){
    printf("e %lld %u %016llx %lld %u", sqlite3BtreeIntegerKey(pCur), nPayload,
           rc ? 0ULL : fnv(a, nPayload), sqlite3BtreeOffset(pCur), nLocal);
  }else{
    printf("e %u %016llx %lld %u", nPayload,
           rc ? 0ULL : fnv(a, nPayload), sqlite3BtreeOffset(pCur), nLocal);
  }
  if( rc ) printf(" rc=%d", rc);
  if( n%37==0 ) printf(" est=%lld", sqlite3BtreeRowCountEst(pCur));
  printf("\n");
  aKey = realloc(aKey, sizeof(i64)*(nKey+1));
  apRec = realloc(apRec, sizeof(apRec[0])*(nKey+1));
  anRec = realloc(anRec, sizeof(int)*(nKey+1));
  aKey[nKey] = intKey ? sqlite3BtreeIntegerKey(pCur) : 0;
  apRec[nKey] = a;
  anRec[nKey] = nPayload;
  nKey++;
}

/* The key at the cursor, for the seek and restore lines. */
static void printAt(BtCursor *pCur, int intKey){
  if( sqlite3BtreeEof(pCur) ){
    printf(" eof");
  }else if( intKey ){
    printf(" at=%lld", sqlite3BtreeIntegerKey(pCur));
  }else{
    u32 n = sqlite3BtreePayloadSize(pCur);
    unsigned char *a = malloc(n+1);
    int rc = sqlite3BtreePayload(pCur, 0, n, a);
    printf(" at=%016llx", rc ? 0ULL : fnv(a, n));
    free(a);
  }
}

static void nextAfter(BtCursor *pCur, int intKey){
  int rc = sqlite3BtreeNext(pCur, 0);
  printf(" next=%d", rc);
  printAt(pCur, intKey);
  printf("\n");
}

static int sgn(int x){ return x<0 ? -1 : x>0; }

static void walkTree(Btree *p, Pgno iRoot, int intKey){
  BtCursor *pCur = malloc(sqlite3BtreeCursorSize());
  int rc, res, i, n;
  sqlite3BtreeCursorZero(pCur);
  rc = sqlite3BtreeCursor(p, iRoot, 0, intKey ? 0 : gKeyInfo, pCur);
  printf("tree %u %d %d\n", iRoot, intKey, rc);
  if( rc ){ free(pCur); return; }
  for(i=0; i<nKey; i++) free(apRec[i]);
  nKey = 0;

  /* Forward. */
  rc = sqlite3BtreeFirst(pCur, &res);
  printf("first %d %d\n", rc, res);
  n = 0;
  while( rc==SQLITE_OK && !sqlite3BtreeEof(pCur) ){
    printEntry(p, pCur, intKey, n++);
    rc = sqlite3BtreeNext(pCur, 0);
  }
  printf("end %d\n", rc);

  /* Backward. */
  rc = sqlite3BtreeLast(pCur, &res);
  printf("last %d %d\n", rc, res);
  n = 0;
  while( rc==SQLITE_OK && !sqlite3BtreeEof(pCur) ){
    if( (n++)%5==0 ){ printf("p"); printAt(pCur, intKey); printf("\n"); }
    rc = sqlite3BtreePrevious(pCur, 0);
  }
  printf("end %d %d\n", rc, n);

  {
    i64 nEntry = -1;
    rc = sqlite3BtreeCount(gDb, pCur, &nEntry);
    printf("count %d %lld\n", rc, nEntry);
  }

  /* Seeks. */
  if( intKey ){
    i64 aExtra[] = { 0, 1, -2, (i64)0x7fffffffffffffffLL,
                     (i64)(-0x7fffffffffffffffLL-1), 1000000, 4294967295LL };
    for(i=0; i<nKey + (int)(sizeof(aExtra)/sizeof(aExtra[0])); i++){
      i64 k;
      int d;
      if( i<nKey ){
        if( i%3 ) continue;
        k = aKey[i];
      }else{
        k = aExtra[i-nKey];
      }
      for(d=-1; d<=1; d++){
        i64 kk = k + d;
        int bias = (i+d)&1;
        if( (d<0 && k==(i64)(-0x7fffffffffffffffLL-1))
         || (d>0 && k==(i64)0x7fffffffffffffffLL) ) continue;
        rc = sqlite3BtreeTableMoveto(pCur, kk, bias, &res);
        printf("s %lld %d %d %d", kk, bias, rc, res);
        printAt(pCur, intKey);
        if( (i+d)%4==0 ) nextAfter(pCur, intKey); else printf("\n");
      }
    }
  }else if( nKey>0 ){
    UnpackedRecord *pRec = sqlite3VdbeAllocUnpackedRecord(gKeyInfo);
    for(i=0; i<nKey; i++){
      int mode;
      if( i%2 ) continue;
      for(mode=0; mode<4; mode++){
        /* Unpack stops at the previous nField: start from the maximum. */
        pRec->nField = gKeyInfo->nKeyField + 1;
        sqlite3VdbeRecordUnpack(anRec[i], apRec[i], pRec);
        if( mode==1 ){ pRec->nField = 1; pRec->default_rc = -1; }
        if( mode==2 ){ pRec->nField = 1; pRec->default_rc = +1; }
        if( mode==3 ){ pRec->default_rc = +1; }
        rc = sqlite3BtreeIndexMoveto(pCur, pRec, &res);
        printf("x %d %d %d %d", i, mode, rc, sgn(res));
        printAt(pCur, intKey);
        if( (i+mode)%3==0 ) nextAfter(pCur, intKey); else printf("\n");
      }
    }
    sqlite3DbFree(gDb, pRec);
  }

  /* Save and restore. */
  for(i=0; i<nKey; i+= 1 + nKey/7){
    int j, bDiff = -1;
    rc = sqlite3BtreeFirst(pCur, &res);
    for(j=0; j<i && rc==SQLITE_OK; j++) rc = sqlite3BtreeNext(pCur, 0);
    if( rc==SQLITE_OK ) rc = saveCursorPosition(pCur);
    printf("r %d %d st=%d", i, rc, pCur->eState);
    if( rc==SQLITE_OK ){
      rc = sqlite3BtreeCursorRestore(pCur, &bDiff);
      printf(" %d %d st=%d skip=%d", rc, bDiff, pCur->eState, pCur->skipNext);
      printAt(pCur, intKey);
    }
    nextAfter(pCur, intKey);
  }

  /* Partial reads through overflow chains. */
  rc = sqlite3BtreeFirst(pCur, &res);
  n = 0;
  while( rc==SQLITE_OK && !sqlite3BtreeEof(pCur) ){
    u32 nPayload = sqlite3BtreePayloadSize(pCur);
    u32 nLocal;
    (void)sqlite3BtreePayloadFetch(pCur, &nLocal);
    if( nPayload>nLocal ){
      int k;
      unsigned char *a = malloc(nPayload);
      for(k=0; k<4; k++){
        u32 off = rndN(nPayload);
        u32 amt = rndN(nPayload - off) + 1;
        if( k==3 ){ off = nPayload - 1; amt = 1; }
        rc = sqlite3BtreePayload(pCur, off, amt, a);
        printf("o %d %u %u %d %016llx\n", n, off, amt, rc,
               rc ? 0ULL : fnv(a, amt));
      }
      free(a);
    }
    n++;
    rc = sqlite3BtreeNext(pCur, 0);
  }

  sqlite3BtreeCloseCursor(pCur);
  free(pCur);
}

static void walk(const char *zScratch, const char *zSrc){
  char zDb[600], zWal[600], zSrcWal[600];
  const char *zBase = strrchr(zSrc, '/') ? strrchr(zSrc, '/')+1 : zSrc;
  Btree *p;
  int rc, i;
  u32 iSchema = 0;
  sqlite3_stmt *pStmt;
  int nTree = 0;
  Pgno aRoot[100];
  int aIntKey[100];

  sqlite3_snprintf(sizeof(zDb), zDb, "%s/%s", zScratch, zBase);
  sqlite3_snprintf(sizeof(zWal), zWal, "%s-wal", zDb);
  sqlite3_snprintf(sizeof(zSrcWal), zSrcWal, "%s-wal", zSrc);
  unlink(zWal);
  copyFile(zSrc, zDb);
  copyFile(zSrcWal, zWal);

  check(sqlite3_open_v2(zDb, &gDb, SQLITE_OPEN_READWRITE, 0), gDb, zDb);
  /* The list of b-trees, read with SQL before the b-tree is used directly. */
  aRoot[nTree] = 1; aIntKey[nTree++] = 1;
  rc = sqlite3_prepare_v2(gDb,
      "SELECT rootpage, type='table' AND sql NOT LIKE '%WITHOUT ROWID%'"
      " FROM sqlite_schema WHERE rootpage>0 ORDER BY rowid", -1, &pStmt, 0);
  while( rc==SQLITE_OK && sqlite3_step(pStmt)==SQLITE_ROW ){
    aRoot[nTree] = sqlite3_column_int(pStmt, 0);
    aIntKey[nTree++] = sqlite3_column_int(pStmt, 1);
  }
  sqlite3_finalize(pStmt);
  /* SQL above ended its read transaction; the walk starts a fresh one. */

  gKeyInfo = sqlite3KeyInfoAlloc(gDb, 20, 0);
  p = gDb->aDb[0].pBt;
  rngState = 0x9e3779b97f4a7c15ULL;
  printf("db %s\n", zBase);
  for(i=0; i<nTree; i++) printf("root %u %d\n", aRoot[i], aIntKey[i]);
  sqlite3BtreeEnter(p);
  rc = sqlite3BtreeBeginTrans(p, 0, (int*)&iSchema);
  printf("begin %d %u ps=%d usable=%d res=%d npage=%u av=%d\n", rc, iSchema,
         sqlite3BtreeGetPageSize(p),
         sqlite3BtreeGetPageSize(p) - sqlite3BtreeGetReserveNoMutex(p),
         sqlite3BtreeGetReserveNoMutex(p),
         sqlite3BtreeLastPage(p), sqlite3BtreeGetAutoVacuum(p));
  if( rc!=SQLITE_OK ){
    sqlite3BtreeLeave(p);
    sqlite3KeyInfoUnref(gKeyInfo);
    sqlite3_close(gDb);
    return;
  }
  for(i=0; i<=8; i++){
    u32 v;
    sqlite3BtreeGetMeta(p, i, &v);
    printf("meta %d %u\n", i, v);
  }
  for(i=0; i<nTree; i++) walkTree(p, aRoot[i], aIntKey[i]);
  rc = sqlite3BtreeCommit(p);
  printf("commit %d\n", rc);
  sqlite3BtreeLeave(p);
  sqlite3KeyInfoUnref(gKeyInfo);
  sqlite3_close(gDb);
}

int main(int argc, char **argv){
  int i;
  if( argc>=3 && strcmp(argv[1], "gen")==0 ){
    gen(argv[2]);
    return 0;
  }
  if( argc>=4 && strcmp(argv[1], "walk")==0 ){
    for(i=3; i<argc; i++) walk(argv[2], argv[i]);
    return 0;
  }
  fprintf(stderr, "usage: %s gen DIR | walk SCRATCH DB...\n", argv[0]);
  return 1;
}
