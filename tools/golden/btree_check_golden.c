/*
** Golden data for the b-tree integrity check, and for reading damaged
** files.
**
** Built against the SQLite amalgamation (#include "sqlite3.c").  For each
** database given, makes damaged copies (random byte flips, page-header
** fields, cell pointers, whole pages copied over others, child and
** overflow pointers, the freelist head), then on each copy:
**
**   - runs sqlite3BtreeIntegrityCheck over all b-trees (and again with a
**     partial check of the first table) and prints the result code, the
**     error count, the row counts and every message line;
**   - walks every b-tree with a cursor (First/Next, reading each payload)
**     and prints the result codes and counts.
**
** The Rust test damages the files the same way and must print the same.
**
** Usage: btree_check_golden SCRATCH nVariant DB... > btree_check.txt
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

static unsigned char *readFile(const char *z, long *pn){
  int fd = open(z, O_RDONLY);
  struct stat st;
  unsigned char *a;
  if( fd<0 ){ *pn = -1; return 0; }
  fstat(fd, &st);
  a = malloc(st.st_size+1);
  if( read(fd, a, st.st_size)!=st.st_size ){ perror("read"); exit(1); }
  close(fd);
  *pn = st.st_size;
  return a;
}
static void writeFile(const char *z, const unsigned char *a, long n){
  int fd;
  unlink(z);
  fd = open(z, O_CREAT|O_WRONLY|O_TRUNC, 0644);
  if( write(fd, a, n)!=n ){ perror("write"); exit(1); }
  close(fd);
}

/* Damage the image a[0..n) of a database with page size ps.  The Rust
** test has the same function. */
static void damage(unsigned char *a, long n, int ps){
  int nPage = (int)(n/ps);
  int kind = rndN(7);
  int pg = 1 + rndN(nPage);
  unsigned char *p = &a[(long)(pg-1)*ps];
  int hdr = pg==1 ? 100 : 0;
  int k;
  printf("damage %d page %d", kind, pg);
  switch( kind ){
    case 0: {            /* flip 1..3 bytes */
      int m = 1 + rndN(3);
      for(k=0; k<m; k++){
        int o = rndN(ps);
        int x = 1 + rndN(255);
        if( pg==1 && o<100 ) o += 100;
        p[o] ^= (unsigned char)x;
        printf(" x%d^%d", o, x);
      }
      break;
    }
    case 1: {            /* a page-header field */
      int o = hdr + 1 + rndN(7);
      int x = rndN(256);
      p[o] = (unsigned char)x;
      printf(" h%d=%d", o, x);
      break;
    }
    case 2: {            /* a cell pointer */
      int nCell = (p[hdr+3]<<8) | p[hdr+4];
      int o = hdr + 8 + (p[hdr]==2 || p[hdr]==5 ? 4 : 0);
      if( nCell>0 ){
        int i = rndN(nCell);
        int x = rndN(ps);
        o += 2*i;
        if( o+1 < ps ){ p[o] = (unsigned char)(x>>8); p[o+1] = (unsigned char)x; }
        printf(" c%d=%d", o, x);
      }
      break;
    }
    case 3: {            /* copy another page over this one */
      int src = 1 + rndN(nPage);
      if( src!=pg && pg!=1 ){
        memcpy(p, &a[(long)(src-1)*ps], ps);
        if( src==1 ){ memset(p, 0, 100); }
        printf(" copy%d", src);
      }
      break;
    }
    case 4: {            /* a 4-byte pointer somewhere */
      int o = rndN(ps-4);
      unsigned x = rndN(nPage+3);
      if( pg==1 && o<100 ) o += 100;
      p[o] = (unsigned char)(x>>24); p[o+1] = (unsigned char)(x>>16);
      p[o+2] = (unsigned char)(x>>8); p[o+3] = (unsigned char)x;
      printf(" p%d=%u", o, x);
      break;
    }
    case 5: {            /* freelist head or count, largest root, incr-vacuum */
      static const int aOff[] = {32, 36, 52, 64};
      int o = aOff[rndN(4)];
      unsigned x = rndN(nPage+3);
      a[o] = (unsigned char)(x>>24); a[o+1] = (unsigned char)(x>>16);
      a[o+2] = (unsigned char)(x>>8); a[o+3] = (unsigned char)x;
      printf(" f%d=%u", o, x);
      break;
    }
    default: {           /* zero a run of bytes */
      int o = rndN(ps);
      int m = 1 + rndN(64);
      if( pg==1 && o<100 ) o += 100;
      if( o+m>ps ) m = ps-o;
      memset(&p[o], 0, m);
      printf(" z%d+%d", o, m);
      break;
    }
  }
  printf("\n");
}

static void printCheck(sqlite3 *db, Btree *p, Pgno *aRoot, int nRoot){
  Mem *aCnt = sqlite3DbMallocZero(db, sizeof(Mem)*(nRoot+1));
  int nErr = 0, rc, i;
  char *zErr = 0;
  for(i=0; i<nRoot; i++) aCnt[i].flags = MEM_Null;
  rc = sqlite3BtreeIntegrityCheck(db, p, aRoot, aCnt, nRoot, 100, &nErr, &zErr);
  printf("check %d %d", rc, nErr);
  for(i=0; i<nRoot; i++) printf(" %lld", aCnt[i].u.i);
  printf("\n");
  if( zErr ){
    char *z = zErr, *e;
    while( (e = strchr(z, '\n'))!=0 ){
      printf("| %.*s\n", (int)(e-z), z);
      z = e+1;
    }
    printf("| %s\n", z);
    sqlite3_free(zErr);
  }
  sqlite3DbFree(db, aCnt);
}

static void walkAll(Btree *p, KeyInfo *pKI, Pgno *aRoot, int *aIntKey, int nRoot){
  int i;
  for(i=0; i<nRoot; i++){
    BtCursor *c = malloc(sqlite3BtreeCursorSize());
    int rc, res, n = 0;
    sqlite3BtreeCursorZero(c);
    rc = sqlite3BtreeCursor(p, aRoot[i], 0, aIntKey[i] ? 0 : pKI, c);
    if( rc==SQLITE_OK ){
      rc = sqlite3BtreeFirst(c, &res);
      while( rc==SQLITE_OK && !sqlite3BtreeEof(c) && n<100000 ){
        u32 sz = sqlite3BtreePayloadSize(c);
        unsigned char *a = malloc(sz+1);
        rc = sqlite3BtreePayload(c, 0, sz, a);
        free(a);
        if( rc ) break;
        n++;
        rc = sqlite3BtreeNext(c, 0);
      }
      sqlite3BtreeCloseCursor(c);
    }
    printf("walk %u %d %d\n", aRoot[i], rc, n);
    free(c);
  }
}

int main(int argc, char **argv){
  int iDb, nVar;
  char zCopy[600];
  if( argc<4 ){
    fprintf(stderr, "usage: %s SCRATCH nVariant DB...\n", argv[0]);
    return 1;
  }
  nVar = atoi(argv[2]);
  sqlite3_snprintf(sizeof(zCopy), zCopy, "%s/c.db", argv[1]);
  for(iDb=3; iDb<argc; iDb++){
    const char *zBase = strrchr(argv[iDb], '/') ? strrchr(argv[iDb], '/')+1 : argv[iDb];
    long n;
    unsigned char *aOrig = readFile(argv[iDb], &n);
    sqlite3 *db;
    sqlite3_stmt *pStmt;
    Pgno aRoot[64];
    int aIntKey[64];
    int nRoot = 0, ps, v;
    /* The b-trees, from the undamaged file. */
    writeFile(zCopy, aOrig, n);
    sqlite3_open_v2(zCopy, &db, SQLITE_OPEN_READWRITE, 0);
    aRoot[nRoot] = 1; aIntKey[nRoot++] = 1;
    if( sqlite3_prepare_v2(db,
          "SELECT rootpage, type='table' AND sql NOT LIKE '%WITHOUT ROWID%'"
          " FROM sqlite_schema WHERE rootpage>0 ORDER BY rowid", -1, &pStmt, 0)==0 ){
      while( sqlite3_step(pStmt)==SQLITE_ROW ){
        aRoot[nRoot] = sqlite3_column_int(pStmt, 0);
        aIntKey[nRoot++] = sqlite3_column_int(pStmt, 1);
      }
      sqlite3_finalize(pStmt);
    }
    ps = sqlite3BtreeGetPageSize(db->aDb[0].pBt);
    sqlite3_close(db);
    printf("db %s ps=%d", zBase, ps);
    for(v=0; v<nRoot; v++) printf(" %u:%d", aRoot[v], aIntKey[v]);
    printf("\n");
    rngState = 0x9E3779B97F4A7C15ULL ^ (unsigned long long)n;
    for(v=0; v<nVar; v++){
      unsigned char *a = malloc(n);
      Btree *p;
      KeyInfo *pKI;
      int rc, d, nd = 1 + rndN(3);
      memcpy(a, aOrig, n);
      printf("variant %d\n", v);
      for(d=0; d<nd; d++) damage(a, n, ps);
      writeFile(zCopy, a, n);
      { char z[700]; sqlite3_snprintf(sizeof(z), z, "%s-wal", zCopy); unlink(z); }
      free(a);
      sqlite3_open_v2(zCopy, &db, SQLITE_OPEN_READWRITE, 0);
      p = db->aDb[0].pBt;
      pKI = sqlite3KeyInfoAlloc(db, 20, 0);
      sqlite3BtreeEnter(p);
      rc = sqlite3BtreeBeginTrans(p, 0, 0);
      printf("begin %d\n", rc);
      if( rc==SQLITE_OK ){
        Pgno aPart[2];
        printCheck(db, p, aRoot, nRoot);
        aPart[0] = 0; aPart[1] = aRoot[nRoot>1 ? 1 : 0];
        printCheck(db, p, aPart, 2);
        walkAll(p, pKI, aRoot, aIntKey, nRoot);
        sqlite3BtreeCommit(p);
      }
      sqlite3BtreeLeave(p);
      sqlite3KeyInfoUnref(pKI);
      sqlite3_close(db);
    }
    free(aOrig);
  }
  return 0;
}
