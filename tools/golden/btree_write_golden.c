/*
** Golden data for the b-tree write path (btree.c: insert, delete,
** balancing, the freelist, create/clear/drop table, auto-vacuum,
** savepoints, commit).
**
** Built against the SQLite amalgamation (#include "sqlite3.c").  Runs
** random scripts directly on the b-tree of a fresh database and prints
** every operation with its arguments and result.  After each commit it
** prints the size and a hash of the database file, so the Rust port must
** produce byte-identical files.  The Rust test reads the operations from
** this output and replays them.
**
** Usage: btree_write_golden <scratch-dir> [nScenario] > btree_write.txt
**
** Scenario header:
**   # <n> ps=<page size> res=<reserved bytes> av=<0|1|2> sd=<0|1|2>
** Operations (one per line, "<op> <args>\t<result>"):
**   begin | commit | rollback | spopen N | sprelease N | sprollback N
**   create <1=table|2=index>            -> rc root
**   ins <root> <rowid> <nData> <nZero> <seed> <flags> [<seek>]
**   insi <root> <a> <blobLen> <seed> <flags> <bulk>  (index: (a, blob, seed))
**   del <root> <rowid> <flags>          -> seek res, rc, [next key]
**   deli <root> <a> <blobLen> <seed> <flags>
**   scan <root>                         -> rc count hash
**   clear <root> | drop <root> | incr | meta <i> <v>
**   rdseek <root> <rowid> | rdnext      (a second cursor on a table)
*/
#include "sqlite3.c"
#include <unistd.h>
#include <fcntl.h>
#include <sys/stat.h>

static unsigned long long rngState = 0x2545F4914F6CDD1DULL;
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
static unsigned long long fnvAdd(unsigned long long h, const unsigned char *a, long n){
  long i;
  for(i=0; i<n; i++){ h ^= a[i]; h *= 0x100000001b3ULL; }
  return h;
}

/* Payload bytes from a seed (the Rust test has the same function). */
static void genBytes(unsigned seed, unsigned char *a, int n){
  unsigned long long s = ((unsigned long long)seed * 0x9E3779B97F4A7C15ULL) | 1;
  int i;
  for(i=0; i<n; i++){
    s ^= s << 13; s ^= s >> 7; s ^= s << 17;
    a[i] = (unsigned char)(s >> 56);
  }
}

/* The record (a INTEGER, b BLOB(blen), seed INTEGER). */
static int buildRecord(i64 a, int blen, unsigned seed, unsigned char *out){
  int n = 0, t = 12 + 2*blen, nt;
  unsigned char aType[10];
  nt = sqlite3PutVarint(aType, t);
  out[n++] = (unsigned char)(3 + nt);
  out[n++] = 6;
  memcpy(&out[n], aType, nt); n += nt;
  out[n++] = 6;
  { int k; for(k=7; k>=0; k--) out[n++] = (unsigned char)(a >> (k*8)); }
  genBytes(seed, &out[n], blen); n += blen;
  { int k; for(k=7; k>=0; k--) out[n++] = (unsigned char)((i64)seed >> (k*8)); }
  return n;
}

static char zDb[600];
static sqlite3 *db;
static Btree *p;
static KeyInfo *pKeyInfo;

static int iCurScn, nCommit;
static void printFile(void){
  int fd = open(zDb, O_RDONLY);
  if( fd<0 ){ printf(" f=-"); return; }
  {
    off_t n = lseek(fd, 0, SEEK_END);
    unsigned char *a = malloc(n+1);
    if( pread(fd, a, n, 0)!=n ){ perror("pread"); exit(1); }
    close(fd);
    if( getenv("BTW_DUMP") ){
      char z[700];
      int fd2;
      sqlite3_snprintf(sizeof(z), z, "%s/c-%d-%d.db", getenv("BTW_DUMP"),
                       iCurScn, nCommit++);
      fd2 = open(z, O_CREAT|O_WRONLY|O_TRUNC, 0644);
      if( write(fd2, a, n)!=n ){ perror("dump"); }
      close(fd2);
    }
    printf(" f=%lld:%016llx", (long long)n, fnv(a, n));
    free(a);
  }
}

/* Tables known to the script. */
#define MXT 8
static Pgno aRoot[MXT];
static int aIntKey[MXT];
static int nTab;
static int inTrans;
static int nSp;
/* Table lists to restore on rollback: [0] at begin, [n+1] at savepoint n. */
static Pgno aSnapRoot[40][MXT];
static int aSnapIntKey[40][MXT];
static int aSnapN[40];
static void snap(int i){
  memcpy(aSnapRoot[i], aRoot, sizeof(aRoot));
  memcpy(aSnapIntKey[i], aIntKey, sizeof(aIntKey));
  aSnapN[i] = nTab;
}
static void restore(int i){
  memcpy(aRoot, aSnapRoot[i], sizeof(aRoot));
  memcpy(aIntKey, aSnapIntKey[i], sizeof(aIntKey));
  nTab = aSnapN[i];
}
static BtCursor *pRd = 0;       /* reader cursor */
static int rdIntKey;

static BtCursor *openCsr(Pgno root, int intKey, int wr){
  BtCursor *c = malloc(sqlite3BtreeCursorSize());
  int rc;
  sqlite3BtreeCursorZero(c);
  rc = sqlite3BtreeCursor(p, root, wr ? BTREE_WRCSR : 0, intKey ? 0 : pKeyInfo, c);
  if( rc ){ fprintf(stderr, "cursor %d\n", rc); exit(1); }
  return c;
}
static void closeCsr(BtCursor *c){
  sqlite3BtreeCloseCursor(c);
  free(c);
}
static void closeReader(void){
  if( pRd ){ closeCsr(pRd); pRd = 0; }
}

static void printKey(BtCursor *c, int intKey){
  if( sqlite3BtreeEof(c) ){ printf(" eof"); return; }
  if( intKey ){
    printf(" k=%lld", sqlite3BtreeIntegerKey(c));
  }else{
    u32 n = sqlite3BtreePayloadSize(c);
    unsigned char *a = malloc(n+1);
    int rc = sqlite3BtreePayload(c, 0, n, a);
    printf(" k=%016llx", rc ? 0ULL : fnv(a, n));
    free(a);
  }
}

static int pickTable(int wantIntKey){
  int i, j = rndN(nTab ? nTab : 1);
  for(i=0; i<nTab; i++){
    int k = (i+j) % nTab;
    if( wantIntKey<0 || aIntKey[k]==wantIntKey ) return k;
  }
  return -1;
}

/* A rowid: mostly near existing ones, some appends, some extremes. */
static i64 pickRowid(void){
  switch( rndN(10) ){
    case 0: return (i64)rndN(1000000) - 500000;
    case 1: return (i64)rnd() * 1000;
    case 2: return 1000 + rndN(50);
    default: return rndN(400);
  }
}
static int pickSize(int ps){
  switch( rndN(12) ){
    case 0: return 0;
    case 1: case 2: return 200 + rndN(ps);
    case 3: return ps + rndN(3*ps);
    default: return rndN(60);
  }
}


/* A separate generator for the bulk operations, seeded from the line. */
static unsigned long long lcl;
static unsigned lrnd(void){
  lcl ^= lcl << 13; lcl ^= lcl >> 7; lcl ^= lcl << 17;
  return (unsigned)(lcl >> 11);
}

/* fill: n inserts with keys and sizes drawn from lrnd() seeded by seed0. */
static int fillTable(Pgno root, int intKey, int n, unsigned seed0, int ps,
                     unsigned char *aBuf){
  BtCursor *c = openCsr(root, intKey, 1);
  int i, rc = SQLITE_OK;
  lcl = ((unsigned long long)seed0 << 1) | 1;
  for(i=0; i<n && rc==SQLITE_OK; i++){
    BtreePayload pl;
    unsigned r1 = lrnd(), r2 = lrnd(), r3 = lrnd();
    memset(&pl, 0, sizeof(pl));
    if( intKey ){
      int nData = (r3%10==0) ? ps + r2%(2*ps) : r2%(ps/2);
      genBytes(r3, aBuf, nData);
      pl.nKey = r1 % 100000; pl.pData = aBuf; pl.nData = nData;
    }else{
      int blen = (r3%10==0) ? ps/2 + r2%ps : r2%(ps/3);
      pl.pKey = aBuf;
      pl.nKey = buildRecord(r1%1000, blen, r3%100000, aBuf);
    }
    rc = sqlite3BtreeInsert(c, &pl, 0, 0);
  }
  closeCsr(c);
  return rc;
}

/* purge: delete every m-th entry (starting at entry r), with or without
** BTREE_SAVEPOSITION.  Returns rc; *pnDel gets the number deleted. */
static int purgeTable(Pgno root, int intKey, int m, int r, int sp, int *pnDel){
  BtCursor *c = openCsr(root, intKey, 1);
  int rc, res, i = 0;
  *pnDel = 0;
  rc = sqlite3BtreeFirst(c, &res);
  while( rc==SQLITE_OK && !sqlite3BtreeEof(c) ){
    if( (i++)%m==r ){
      if( sp ){
        rc = sqlite3BtreeDelete(c, BTREE_SAVEPOSITION);
        if( rc==SQLITE_OK ){ (*pnDel)++; rc = sqlite3BtreeNext(c, 0); }
      }else{
        /* Without SAVEPOSITION the cursor is lost: seek back by count. */
        int j;
        rc = sqlite3BtreeDelete(c, 0);
        if( rc ) break;
        (*pnDel)++;
        rc = sqlite3BtreeFirst(c, &res);
        for(j=0; j<i-*pnDel && rc==SQLITE_OK && !sqlite3BtreeEof(c); j++){
          rc = sqlite3BtreeNext(c, 0);
        }
      }
    }else{
      rc = sqlite3BtreeNext(c, 0);
    }
  }
  if( rc==SQLITE_DONE ) rc = SQLITE_OK;
  closeCsr(c);
  return rc;
}

/* Every page as the pager holds it, after each operation in a
** transaction ("h <hash>" lines). */
static void printPageHash(void){
  BtShared *pBt = p->pBt;
  Pgno i, n = pBt->nPage;
  unsigned long long h = 0xcbf29ce484222325ULL;
  for(i=1; i<=n; i++){
    DbPage *pPg;
    if( i==PENDING_BYTE_PAGE(pBt) ) continue;
    if( sqlite3PagerGet(pBt->pPager, i, &pPg, 0) ){ printf("h err\n"); return; }
    h = fnvAdd(h, sqlite3PagerGetData(pPg), pBt->pageSize);
    sqlite3PagerUnref(pPg);
  }
  printf("h %u %016llx\n", n, h);
}

static void scan(Pgno root, int intKey){
  BtCursor *c = openCsr(root, intKey, 0);
  int res, rc;
  long n = 0;
  unsigned long long h = 0xcbf29ce484222325ULL;
  rc = sqlite3BtreeFirst(c, &res);
  while( rc==SQLITE_OK && !sqlite3BtreeEof(c) ){
    u32 sz = sqlite3BtreePayloadSize(c);
    unsigned char *a = malloc(sz+9);
    if( intKey ){
      i64 k = sqlite3BtreeIntegerKey(c);
      h = fnvAdd(h, (unsigned char*)&k, 8);
    }
    rc = sqlite3BtreePayload(c, 0, sz, a);
    if( rc ){ free(a); break; }
    h = fnvAdd(h, a, sz);
    free(a);
    n++;
    rc = sqlite3BtreeNext(c, 0);
  }
  if( rc==SQLITE_DONE ) rc = SQLITE_OK;
  printf("\t%d %ld %016llx\n", rc, n, h);
  closeCsr(c);
}

static void runScenario(int iScn){
  static const int aPs[] = {512, 1024, 4096, 1024, 2048, 512, 8192, 65536};
  int ps = aPs[rndN(8)];
  int res = rndN(4)==0 ? rndN(40) : 0;
  int av = rndN(3);
  int sd = rndN(4)==0 ? 1 + rndN(2) : 0;
  int nOp = 60 + rndN(200);
  int i, rc;
  unsigned char *aBuf = malloc(5*65536);

  if( ps==65536 ){ nOp = 30; }
  unlink(zDb);
  { char z[700]; sqlite3_snprintf(sizeof(z), z, "%s-journal", zDb); unlink(z); }
  rc = sqlite3_open_v2(zDb, &db, SQLITE_OPEN_READWRITE|SQLITE_OPEN_CREATE, 0);
  if( rc ){ fprintf(stderr, "open %d\n", rc); exit(1); }
  p = db->aDb[0].pBt;
  pKeyInfo = sqlite3KeyInfoAlloc(db, 3, 0);
  sqlite3BtreeEnter(p);
  sqlite3BtreeSetPageSize(p, ps, res, 0);
  sqlite3BtreeSetAutoVacuum(p, av);
  if( sd==1 ) sqlite3BtreeSecureDelete(p, 1);
  if( sd==2 ) p->pBt->btsFlags |= BTS_OVERWRITE;
  printf("# %d ps=%d res=%d av=%d sd=%d\n", iScn, ps, res, av, sd);
  iCurScn = iScn; nCommit = 0;
  nTab = 0; inTrans = 0; nSp = 0;

  for(i=0; i<nOp; i++){
    int x = rndN(100);
    if( inTrans && i>0 ) printPageHash();
    if( !inTrans ){
      rc = sqlite3BtreeBeginTrans(p, 1, 0);
      printf("begin\t%d\n", rc);
      inTrans = 1;
      snap(0);
      continue;
    }
    if( nTab==0 || (x<4 && nTab<MXT) ){
      int t = rndN(3)==0 ? 2 : 1;
      Pgno root = 0;
      rc = sqlite3BtreeCreateTable(p, &root, t==1 ? BTREE_INTKEY : BTREE_BLOBKEY);
      printf("create %d\t%d %u\n", t, rc, root);
      if( rc==SQLITE_OK ){ aRoot[nTab] = root; aIntKey[nTab] = (t==1); nTab++; }
      continue;
    }
    if( x<6 ){
      int k = pickTable(-1);
      int n = 20 + rndN(ps<=1024 ? 300 : 150);
      unsigned seed0 = rnd();
      closeReader();
      rc = fillTable(aRoot[k], aIntKey[k], n, seed0, ps, aBuf);
      printf("fill %u %d %d %u\t%d\n", aRoot[k], aIntKey[k], n, seed0, rc);
      continue;
    }
    if( x<8 ){
      int k = pickTable(-1);
      int m = 1 + rndN(4), r = rndN(m), sp = rndN(2), nDel = 0;
      closeReader();
      rc = purgeTable(aRoot[k], aIntKey[k], m, r, sp, &nDel);
      printf("purge %u %d %d %d %d\t%d %d\n", aRoot[k], aIntKey[k], m, r, sp, rc, nDel);
      continue;
    }
    if( x<10 ){
      int k = pickTable(1);
      if( k>=0 ){
        /* Overwrite a row with one of the same size. */
        i64 rowid = pickRowid();
        unsigned seed = rnd();
        int z = rndN(2);
        int r = 0;
        BtCursor *c = openCsr(aRoot[k], 1, 1);
        rc = sqlite3BtreeTableMoveto(c, rowid, 0, &r);
        printf("ovw %u %lld %u %d\t%d %d", aRoot[k], rowid, seed, z, rc, r);
        if( rc==SQLITE_OK && r==0 ){
          BtreePayload pl;
          u32 sz = sqlite3BtreePayloadSize(c);
          int nZero = z ? (int)(sz/3) : 0;
          memset(&pl, 0, sizeof(pl));
          genBytes(seed, aBuf, sz);
          pl.nKey = rowid; pl.pData = aBuf; pl.nData = sz - nZero; pl.nZero = nZero;
          rc = sqlite3BtreeInsert(c, &pl, 0, 0);
          printf(" %d", rc);
        }
        printf("\n");
        closeCsr(c);
        continue;
      }
    }
    if( x<11 ){
      int k = pickTable(0);
      if( k>=0 ){
        /* Insert an index entry that is already there (overwrite). */
        i64 a = (i64)rndN(1000);
        int r = 0;
        BtCursor *c = openCsr(aRoot[k], 0, 1);
        UnpackedRecord *pRec = sqlite3VdbeAllocUnpackedRecord(pKeyInfo);
        int n = buildRecord(a, 0, 0, aBuf);
        sqlite3VdbeRecordUnpack(n, aBuf, pRec);
        pRec->nField = 1;
        pRec->default_rc = -1;
        rc = sqlite3BtreeIndexMoveto(c, pRec, &r);
        printf("ovwi %u %lld\t%d", aRoot[k], a, rc);
        if( rc==SQLITE_OK && r<0 ){ rc = sqlite3BtreeNext(c, 0); }
        if( rc==SQLITE_OK && !sqlite3BtreeEof(c) ){
          BtreePayload pl;
          u32 sz = sqlite3BtreePayloadSize(c);
          rc = sqlite3BtreePayload(c, 0, sz, aBuf);
          memset(&pl, 0, sizeof(pl));
          pl.pKey = aBuf; pl.nKey = sz;
          if( rc==SQLITE_OK ) rc = sqlite3BtreeInsert(c, &pl, 0, 0);
          printf(" %u %d", sz, rc);
        }
        printf("\n");
        sqlite3DbFree(db, pRec);
        closeCsr(c);
        continue;
      }
    }
    if( x<12 ){
      int k = pickTable(1);
      if( k>=0 ){
        /* Insert keeping the cursor's position, then step. */
        i64 rowid = pickRowid();
        int nData = pickSize(ps);
        unsigned seed = rnd();
        int r = 0;
        BtCursor *c = openCsr(aRoot[k], 1, 1);
        BtreePayload pl;
        memset(&pl, 0, sizeof(pl));
        genBytes(seed, aBuf, nData);
        pl.nKey = rowid; pl.pData = aBuf; pl.nData = nData;
        rc = sqlite3BtreeTableMoveto(c, rowid, 0, &r);
        if( rc==SQLITE_OK ) rc = sqlite3BtreeInsert(c, &pl, BTREE_SAVEPOSITION, r);
        printf("insp %u %lld %d %u\t%d %d", aRoot[k], rowid, nData, seed, r, rc);
        if( rc==SQLITE_OK ){
          rc = sqlite3BtreeNext(c, 0);
          printf(" next=%d", rc);
          printKey(c, 1);
        }
        printf("\n");
        closeCsr(c);
        continue;
      }
    }
    if( x<13 ){
      int k = pickTable(1);
      if( k>=0 ){
        /* Delete through a cursor whose position another cursor's insert
        ** made it save. */
        i64 rowid = pickRowid(), rowid2 = pickRowid();
        int nData = pickSize(ps);
        unsigned seed = rnd();
        int r = 0;
        BtCursor *a = openCsr(aRoot[k], 1, 1);
        BtCursor *b = openCsr(aRoot[k], 1, 1);
        BtreePayload pl;
        rc = sqlite3BtreeTableMoveto(a, rowid, 0, &r);
        printf("del2 %u %lld %lld %d %u\t%d %d", aRoot[k], rowid, rowid2, nData,
               seed, rc, r);
        if( rc==SQLITE_OK && r==0 ){
          memset(&pl, 0, sizeof(pl));
          genBytes(seed, aBuf, nData);
          pl.nKey = rowid2; pl.pData = aBuf; pl.nData = nData;
          rc = sqlite3BtreeInsert(b, &pl, 0, 0);
          printf(" %d st=%d", rc, a->eState);
          if( rc==SQLITE_OK ){
            rc = sqlite3BtreeDelete(a, 0);
            printf(" %d", rc);
          }
        }
        printf("\n");
        closeCsr(b);
        closeCsr(a);
        continue;
      }
    }
    if( x<14 ){
      int k = pickTable(1);
      if( k>=0 ){
        /* Incremental blob write (and an invalidated blob cursor). */
        i64 rowid = pickRowid();
        unsigned seed = rnd();
        int inv = rndN(4)==0;
        unsigned r1 = rnd(), r2 = rnd();
        int r = 0;
        BtCursor *c = openCsr(aRoot[k], 1, 1);
        rc = sqlite3BtreeTableMoveto(c, rowid, 0, &r);
        printf("blob %u %lld %u %d %u %u\t%d %d", aRoot[k], rowid, seed, inv, r1, r2, rc, r);
        if( rc==SQLITE_OK && !sqlite3BtreeEof(c) ){
          u32 sz = sqlite3BtreePayloadSize(c);
          rowid = sqlite3BtreeIntegerKey(c);
          printf(" @%lld", rowid);
          if( sz>0 ){
            u32 off = r1 % sz, amt = 1 + r2 % (sz - off);
            sqlite3BtreeIncrblobCursor(c);
            if( inv ){
              BtCursor *o = openCsr(aRoot[k], 1, 1);
              BtreePayload pl;
              memset(&pl, 0, sizeof(pl));
              pl.nKey = rowid; pl.pData = aBuf; pl.nData = 3;
              genBytes(seed, aBuf, 3);
              rc = sqlite3BtreeInsert(o, &pl, 0, 0);
              printf(" i%d", rc);
              closeCsr(o);
            }
            genBytes(seed, aBuf, amt);
            rc = sqlite3BtreePutData(c, off, amt, aBuf);
            printf(" %u %u %d", off, amt, rc);
            if( rc==SQLITE_OK ){
              rc = sqlite3BtreePayload(c, 0, sz, aBuf);
              printf(" %d %016llx", rc, fnv(aBuf, sz));
            }
          }
        }
        printf("\n");
        closeCsr(c);
        continue;
      }
    }
    if( x<15 && nTab>1 ){
      /* Copy rows from one b-tree to another of the same kind. */
      int a = pickTable(-1), b = -1, j;
      for(j=0; j<nTab; j++){
        int kk = (a+1+j) % nTab;
        if( kk!=a && aIntKey[kk]==aIntKey[a] ){ b = kk; break; }
      }
      if( b>=0 ){
        int nMax = 1 + rndN(40), n = 0, res;
        i64 delta = rndN(3)==0 ? 0 : 100000;
        BtCursor *src = openCsr(aRoot[a], aIntKey[a], 0);
        BtCursor *dst = openCsr(aRoot[b], aIntKey[b], 1);
        closeReader();
        rc = sqlite3BtreeFirst(src, &res);
        while( rc==SQLITE_OK && !sqlite3BtreeEof(src) && n<nMax ){
          int loc = 0;
          BtreePayload pl;
          memset(&pl, 0, sizeof(pl));
          if( aIntKey[a] ){
            i64 key = sqlite3BtreeIntegerKey(src) + delta;
            rc = sqlite3BtreeTableMoveto(dst, key, 0, &loc);
            if( rc ) break;
            rc = sqlite3BtreeTransferRow(dst, src, key);
            if( rc ) break;
            pl.nKey = key;
          }else{
            u32 sz = sqlite3BtreePayloadSize(src);
            UnpackedRecord *pRec = sqlite3VdbeAllocUnpackedRecord(pKeyInfo);
            rc = sqlite3BtreePayload(src, 0, sz, aBuf);
            if( rc ){ sqlite3DbFree(db, pRec); break; }
            sqlite3VdbeRecordUnpack(sz, aBuf, pRec);
            rc = sqlite3BtreeIndexMoveto(dst, pRec, &loc);
            sqlite3DbFree(db, pRec);
            if( rc ) break;
            rc = sqlite3BtreeTransferRow(dst, src, 0);
            if( rc ) break;
            pl.pKey = aBuf; pl.nKey = sz;
          }
          rc = sqlite3BtreeInsert(dst, &pl, BTREE_PREFORMAT, loc);
          if( rc ) break;
          n++;
          rc = sqlite3BtreeNext(src, 0);
        }
        if( rc==SQLITE_DONE ) rc = SQLITE_OK;
        printf("xfer %u %u %d %d %lld\t%d %d\n", aRoot[a], aRoot[b], aIntKey[a], nMax,
               delta, rc, n);
        closeCsr(dst);
        closeCsr(src);
        continue;
      }
    }
    if( x<40 ){
      int k = pickTable(1);
      if( k>=0 ){
        i64 rowid = pickRowid();
        int nData = pickSize(ps);
        int nZero = rndN(10)==0 ? rndN(2*ps) : 0;
        unsigned seed = rnd();
        int flags = rndN(4)==0 ? BTREE_APPEND : 0;
        int useSeek = rndN(3)==0;
        int seekRes = 0;
        BtCursor *c = openCsr(aRoot[k], 1, 1);
        BtreePayload pl;
        memset(&pl, 0, sizeof(pl));
        genBytes(seed, aBuf, nData);
        pl.nKey = rowid; pl.pData = aBuf; pl.nData = nData; pl.nZero = nZero;
        printf("ins %u %lld %d %d %u %d", aRoot[k], rowid, nData, nZero, seed, flags);
        if( useSeek ){
          rc = sqlite3BtreeTableMoveto(c, rowid, 0, &seekRes);
          printf(" %d", seekRes);
        }
        rc = sqlite3BtreeInsert(c, &pl, flags, seekRes);
        printf("\t%d\n", rc);
        closeCsr(c);
        continue;
      }
    }
    if( x<55 ){
      int k = pickTable(0);
      if( k>=0 ){
        i64 a = rndN(10)==0 ? (i64)rnd()<<20 : (i64)rndN(50);
        int blen = pickSize(ps);
        unsigned seed = rndN(5000);
        int flags = rndN(6)==0 ? BTREE_APPEND : 0;
        int bulk = rndN(5)==0;
        int n;
        BtCursor *c = openCsr(aRoot[k], 0, 1);
        BtreePayload pl;
        if( bulk ){
          /* Ascending keys with the bulk-load hint, as CREATE INDEX does. */
          static i64 iBulk = 1000000;
          a = iBulk++;
          flags = BTREE_APPEND;
          sqlite3BtreeCursorHintFlags(c, BTREE_BULKLOAD);
        }
        n = buildRecord(a, blen, seed, aBuf);
        memset(&pl, 0, sizeof(pl));
        pl.pKey = aBuf; pl.nKey = n;
        rc = sqlite3BtreeInsert(c, &pl, flags, 0);
        printf("insi %u %lld %d %u %d %d\t%d\n", aRoot[k], a, blen, seed, flags,
               bulk, rc);
        closeCsr(c);
        continue;
      }
    }
    if( x<72 ){
      int k = pickTable(1);
      if( k>=0 ){
        i64 rowid = pickRowid();
        int flags = rndN(2) ? BTREE_SAVEPOSITION : 0;
        BtCursor *c = openCsr(aRoot[k], 1, 1);
        int r = 0;
        rc = sqlite3BtreeTableMoveto(c, rowid, 0, &r);
        printf("del %u %lld %d\t%d %d", aRoot[k], rowid, flags, rc, r);
        if( rc==SQLITE_OK && r==0 ){
          rc = sqlite3BtreeDelete(c, (u8)flags);
          printf(" %d", rc);
          if( rc==SQLITE_OK && flags ){
            rc = sqlite3BtreeNext(c, 0);
            printf(" next=%d", rc);
            printKey(c, 1);
          }
        }
        printf("\n");
        closeCsr(c);
        continue;
      }
    }
    if( x<80 ){
      int k = pickTable(0);
      if( k>=0 ){
        /* Delete the first entry at or after a random key. */
        i64 a = (i64)rndN(50);
        int flags = rndN(2) ? BTREE_SAVEPOSITION : 0;
        BtCursor *c = openCsr(aRoot[k], 0, 1);
        UnpackedRecord *pRec = sqlite3VdbeAllocUnpackedRecord(pKeyInfo);
        int n = buildRecord(a, 0, 0, aBuf);
        int r = 0;
        sqlite3VdbeRecordUnpack(n, aBuf, pRec);
        pRec->nField = 1;
        pRec->default_rc = -1;
        rc = sqlite3BtreeIndexMoveto(c, pRec, &r);
        printf("deli %u %lld %d\t%d", aRoot[k], a, flags, rc);
        if( rc==SQLITE_OK && r<0 ){ rc = sqlite3BtreeNext(c, 0); printf(" n=%d", rc); }
        if( rc==SQLITE_OK && !sqlite3BtreeEof(c) ){
          printKey(c, 0);
          rc = sqlite3BtreeDelete(c, (u8)flags);
          printf(" %d", rc);
          if( rc==SQLITE_OK && flags ){
            rc = sqlite3BtreeNext(c, 0);
            printf(" next=%d", rc);
            printKey(c, 0);
          }
        }
        printf("\n");
        sqlite3DbFree(db, pRec);
        closeCsr(c);
        continue;
      }
    }
    if( x<84 ){
      int k = pickTable(-1);
      printf("scan %u %d", aRoot[k], aIntKey[k]);
      scan(aRoot[k], aIntKey[k]);
      continue;
    }
    if( x<86 ){
      int k = pickTable(1);
      if( k>=0 ){
        i64 rowid = pickRowid();
        int r = 0;
        closeReader();
        pRd = openCsr(aRoot[k], 1, 0);
        rdIntKey = 1;
        rc = sqlite3BtreeTableMoveto(pRd, rowid, 0, &r);
        printf("rdseek %u %lld\t%d %d", aRoot[k], rowid, rc, r);
        printKey(pRd, 1);
        printf("\n");
        continue;
      }
    }
    if( x<89 && pRd ){
      rc = sqlite3BtreeNext(pRd, 0);
      printf("rdnext\t%d", rc);
      if( rc==SQLITE_OK || rc==SQLITE_DONE ) printKey(pRd, 1);
      printf("\n");
      continue;
    }
    if( x<90 && nTab>1 ){
      int k = pickTable(-1);
      i64 nChange = 0;
      closeReader();
      rc = sqlite3BtreeClearTable(p, aRoot[k], &nChange);
      printf("clear %u\t%d %lld\n", aRoot[k], rc, nChange);
      continue;
    }
    if( x<91 && nTab>1 ){
      int k = pickTable(-1);
      int iMoved = 0, j;
      closeReader();
      rc = sqlite3BtreeDropTable(p, aRoot[k], &iMoved);
      printf("drop %u\t%d %d\n", aRoot[k], rc, iMoved);
      if( rc==SQLITE_OK ){
        Pgno gone = aRoot[k];
        for(j=k; j<nTab-1; j++){ aRoot[j] = aRoot[j+1]; aIntKey[j] = aIntKey[j+1]; }
        nTab--;
        for(j=0; j<nTab; j++) if( aRoot[j]==(Pgno)iMoved ) aRoot[j] = gone;
      }
      continue;
    }
    if( x<92 ){
      closeReader();
      rc = sqlite3BtreeIncrVacuum(p);
      printf("incr\t%d\n", rc);
      continue;
    }
    if( x<93 ){
      int m = 1 + rndN(8);
      unsigned v = rnd();
      if( m==4 || m==7 ) m = 6;   /* never break auto-vacuum bookkeeping */
      rc = sqlite3BtreeUpdateMeta(p, m, v);
      printf("meta %d %u\t%d\n", m, v, rc);
      continue;
    }
    if( x<95 && nSp<38 ){
      rc = sqlite3BtreeBeginStmt(p, nSp+1);
      printf("spopen %d\t%d\n", nSp+1, rc);
      if( rc==SQLITE_OK ){ snap(nSp+1); nSp++; }
      continue;
    }
    if( x<97 && nSp>0 && nSp<38 ){
      int n = rndN(nSp);
      int op = rndN(2) ? SAVEPOINT_ROLLBACK : SAVEPOINT_RELEASE;
      closeReader();
      rc = sqlite3BtreeSavepoint(p, op, n);
      printf("%s %d\t%d\n", op==SAVEPOINT_ROLLBACK ? "sprollback" : "sprelease",
             n, rc);
      if( op==SAVEPOINT_RELEASE ){
        nSp = n;
      }else{
        nSp = n+1;
        restore(n+1);
      }
      continue;
    }
    if( x<99 ){
      closeReader();
      rc = sqlite3BtreeCommit(p);
      printf("commit\t%d", rc);
      printFile();
      printf("\n");
      inTrans = 0; nSp = 0;
      continue;
    }
    closeReader();
    rc = sqlite3BtreeRollback(p, SQLITE_OK, 0);
    printf("rollback\t%d\n", rc);
    inTrans = 0; nSp = 0;
    restore(0);
  }
  closeReader();
  if( inTrans ){
    rc = sqlite3BtreeCommit(p);
    printf("commit\t%d", rc);
    printFile();
    printf("\n");
  }
  for(i=0; i<nTab; i++){
    printf("scan %u %d", aRoot[i], aIntKey[i]);
    scan(aRoot[i], aIntKey[i]);
  }
  sqlite3BtreeLeave(p);
  sqlite3KeyInfoUnref(pKeyInfo);
  sqlite3_close(db);
  free(aBuf);
}

int main(int argc, char **argv){
  int i, n = argc>2 ? atoi(argv[2]) : 100;
  if( argc<2 ){
    fprintf(stderr, "usage: %s SCRATCH [nScenario]\n", argv[0]);
    return 1;
  }
  sqlite3_snprintf(sizeof(zDb), zDb, "%s/w.db", argv[1]);
  for(i=0; i<n; i++) runScenario(i);
  return 0;
}
