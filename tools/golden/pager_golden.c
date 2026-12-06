/*
** Golden data for the pager and WAL (pager.c, wal.c, memjournal.c and
** os_unix.c underneath).
**
** Built against the SQLite amalgamation (#include "sqlite3.c").  Runs
** random transaction scripts directly on the pager, the way the b-tree
** drives it, and prints after every operation its result and the files on
** disk:
**
**   rc=<code> st=<pager state> n=<dbSize> db=<size>:<fnv64>
**   j=<journal size>:<fnv64>|- w=<wal size>:<fnv64>|- s=<shm>|-
**
** "Crash" operations copy the database, journal and WAL as they are at that
** moment, open the copy with a new pager and print what it reads after
** recovery (hot-journal rollback or WAL recovery).
**
** The PRNG is seeded (SQLITE_TESTCTRL_PRNG_SEED) and reset at the start of
** each scenario so that journal nonces and WAL salts are reproducible.
**
** Usage: pager_golden <scratch-dir> [nScenario] > tests/data/pager.txt
** Line format:  <op> <args...>\t<result>\t<state>
** Scenario header:  # <scenario number>
*/
#include "sqlite3.c"
#include <unistd.h>
#include <fcntl.h>

static unsigned long long rngState = 0x2545F4914F6CDD1DULL;
static unsigned rnd(void){
  rngState ^= rngState << 13; rngState ^= rngState >> 7; rngState ^= rngState << 17;
  return (unsigned)(rngState >> 11);
}
static unsigned rndN(unsigned n){ return rnd() % n; }

static char zDir[512];
static char zDb[600], zJrnl[600], zWal[600], zShm[600];
static char zCrash[600], zCrashJ[600], zCrashW[600], zCrashS[600];
static sqlite3 *gDb;        /* only used as the checkpoint's "db" argument */

static void reiniter(DbPage *p){ (void)p; }

static unsigned long long fnv(const unsigned char *a, long n){
  unsigned long long h = 0xcbf29ce484222325ULL;
  long i;
  for(i=0; i<n; i++){ h ^= a[i]; h *= 0x100000001b3ULL; }
  return h;
}

static void printFile(const char *zLabel, const char *zPath){
  int fd = open(zPath, O_RDONLY);
  if( fd<0 ){ printf(" %s=-", zLabel); return; }
  {
    off_t n = lseek(fd, 0, SEEK_END);
    unsigned char *a = malloc(n+1);
    pread(fd, a, n, 0);
    close(fd);
    printf(" %s=%lld:%016llx", zLabel, (long long)n, fnv(a, n));
    free(a);
  }
}

static void copyFile(const char *zFrom, const char *zTo){
  int fd = open(zFrom, O_RDONLY);
  unlink(zTo);
  if( fd<0 ) return;
  {
    off_t n = lseek(fd, 0, SEEK_END);
    unsigned char *a = malloc(n+1);
    int fo;
    pread(fd, a, n, 0);
    close(fd);
    fo = open(zTo, O_CREAT|O_WRONLY|O_TRUNC, 0644);
    if( n ) pwrite(fo, a, n, 0);
    close(fo);
    free(a);
  }
}

static void printState(Pager *p, int rc){
  printf("rc=%d st=%d n=%u", rc, p ? p->eState : -1, p ? p->dbSize : 0);
  printFile("db", zDb);
  printFile("j", zJrnl);
  printFile("w", zWal);
  printFile("s", zShm);
  printf("\n");
}

/* Deterministic page contents for a write. */
static void fillPattern(u8 *a, int off, int len, unsigned seed){
  int i;
  unsigned x = seed*2654435761u + 1;
  for(i=0; i<len; i++){
    x = x*1103515245u + 12345u;
    a[off+i] = (u8)(x>>16);
  }
}

static int gNoPsow = 0;      /* open with the URI parameter psow=0 */

static int openPager(Pager **pp, const char *zName, int szPage){
  char zBuf[700];
  int rc;
  int n = (int)strlen(zName);
  u32 sz = (u32)szPage;
  int flags = SQLITE_OPEN_READWRITE|SQLITE_OPEN_CREATE|SQLITE_OPEN_MAIN_DB;
  memset(zBuf, 0, sizeof(zBuf));
  strcpy(zBuf, zName);   /* then "\0key\0value\0...\0\0" */
  if( gNoPsow ){
    memcpy(&zBuf[n+1], "psow\0" "0\0", 7);
    flags |= SQLITE_OPEN_URI;
  }
  rc = sqlite3PagerOpen(sqlite3_vfs_find(0), pp, zBuf, 16, 0, flags, reiniter);
  if( rc==SQLITE_OK ){
    rc = sqlite3PagerSetPagesize(*pp, &sz, -1);
  }
  return rc;
}

/* Open the crash copy, recover, and print the logical content. */
static void crashCheck(int szPage, int bWal){
  Pager *p = 0;
  int rc = openPager(&p, zCrash, szPage);
  unsigned long long h = 0xcbf29ce484222325ULL;
  Pgno n = 0, i;
  if( rc==SQLITE_OK && bWal ){
    sqlite3PagerSetJournalMode(p, PAGER_JOURNALMODE_WAL);
  }
  if( rc==SQLITE_OK ) rc = sqlite3PagerSharedLock(p);
  if( rc==SQLITE_OK ){
    DbPage *pg1 = 0;
    rc = sqlite3PagerGet(p, 1, &pg1, 0);
    n = p->dbSize;
    for(i=1; rc==SQLITE_OK && i<=n; i++){
      DbPage *pg;
      if( i==p->lckPgno ) continue;
      rc = sqlite3PagerGet(p, i, &pg, 0);
      if( rc==SQLITE_OK ){
        const u8 *a = sqlite3PagerGetData(pg);
        int j;
        for(j=0; j<szPage; j++){ h ^= a[j]; h *= 0x100000001b3ULL; }
        sqlite3PagerUnref(pg);
      }
    }
    if( pg1 ) sqlite3PagerUnrefPageOne(pg1);
  }
  printf("rc=%d n=%u content=%016llx", rc, n, h);
  if( p ) sqlite3PagerClose(p, gDb);
  printFile("db", zCrash);
  printFile("j", zCrashJ);
  printFile("w", zCrashW);
  printf("\n");
}

static void scenario(int iScen){
  static const int aSz[] = {512, 1024, 4096};
  static const int aJm[] = {
    PAGER_JOURNALMODE_DELETE, PAGER_JOURNALMODE_PERSIST,
    PAGER_JOURNALMODE_TRUNCATE, PAGER_JOURNALMODE_MEMORY,
    PAGER_JOURNALMODE_WAL, PAGER_JOURNALMODE_DELETE, PAGER_JOURNALMODE_WAL
  };
  Pager *p = 0;
  DbPage *pg1 = 0;
  int szPage = aSz[rndN(3)];
  int jm = aJm[rndN(7)];
  int nCache = 3 + rndN(40);
  int sync = 1 + rndN(4);           /* PAGER_SYNCHRONOUS_OFF..EXTRA */
  int nStep = 40 + rndN(80);
  int bExcl = rndN(6)==0;
  int nSp = 0;                       /* savepoints open */
  int step, rc;
  gNoPsow = rndN(3)==0;

  unlink(zDb); unlink(zJrnl); unlink(zWal); unlink(zShm);
  sqlite3_randomness(0, 0);
  printf("# %d\n", iScen);

  rc = openPager(&p, zDb, szPage);
  if( rc==SQLITE_OK ){
    sqlite3PagerSetCachesize(p, nCache);
    sqlite3PagerSetFlags(p, sync|PAGER_CACHESPILL);
    sqlite3PagerLockingMode(p, bExcl);
    if( jm!=PAGER_JOURNALMODE_WAL ) sqlite3PagerSetJournalMode(p, jm);
  }
  printf("open %d %d %d %d %d %d\t-\t", szPage, jm, nCache, sync, bExcl, gNoPsow);
  printState(p, rc);
  if( rc ) return;

  for(step=0; step<nStep; step++){
    unsigned k = rndN(100);
    int st = p->eState;
    if( pg1==0 && p->pWal && k<25 ){
      /* Checkpoint between transactions (sqlite3BtreeCheckpoint()
      ** refuses while a transaction is open). */
      int nLog = -1, nCkpt = -1;
      int eMode = rndN(4);
      rc = sqlite3PagerCheckpoint(p, gDb, eMode, &nLog, &nCkpt);
      printf("checkpoint %d\t%d %d\t", eMode, nLog, nCkpt);
      printState(p, rc);
      continue;
    }
    if( pg1==0 ){
      /* Start a read transaction, the way lockBtree() does. */
      if( jm==PAGER_JOURNALMODE_WAL && p->pWal==0 && st==PAGER_OPEN ){
        /* As lockBtree(): shared lock, read page 1, then switch to WAL
        ** and release page 1 again. */
        int isOpen = 0;
        rc = sqlite3PagerSharedLock(p);
        if( rc==SQLITE_OK ) rc = sqlite3PagerGet(p, 1, &pg1, 0);
        if( rc==SQLITE_OK ){
          rc = sqlite3PagerOpenWal(p, &isOpen);
          sqlite3PagerUnrefPageOne(pg1);
        }
        pg1 = 0;
        printf("walopen\t-\t");
        printState(p, rc);
        continue;
      }
      rc = sqlite3PagerSharedLock(p);
      if( rc==SQLITE_OK ) rc = sqlite3PagerGet(p, 1, &pg1, 0);
      printf("read\t-\t");
      printState(p, rc);
      if( rc ) pg1 = 0;
      continue;
    }
    if( k<20 ){
      Pgno pgno = 1 + rndN(p->dbSize+2);
      DbPage *pg = 0;
      if( pgno==p->lckPgno ) pgno = 1;
      rc = sqlite3PagerGet(p, pgno, &pg, 0);
      printf("get %u\t", pgno);
      if( rc==SQLITE_OK ){
        printf("%016llx\t", fnv(sqlite3PagerGetData(pg), szPage));
        sqlite3PagerUnref(pg);
      }else{
        printf("-\t");
      }
      printState(p, rc);
    }else if( k<50 ){
      /* Write: begin if needed, then change part of a page. */
      Pgno pgno = 1 + rndN(p->dbSize+3);
      int off = rndN(szPage-16);
      int len = 1 + rndN(szPage-off);
      unsigned seed = rnd();
      DbPage *pg = 0;
      if( pgno==p->lckPgno ) pgno = 2;
      if( st==PAGER_READER ){
        int ex = rndN(4)==0;
        rc = sqlite3PagerBegin(p, ex, 0);
        printf("begin %d\t-\t", ex);
        printState(p, rc);
        if( rc ) continue;
      }
      if( p->eState<PAGER_WRITER_LOCKED ) continue;
      rc = sqlite3PagerGet(p, pgno, &pg, 0);
      if( rc==SQLITE_OK ){
        rc = sqlite3PagerWrite(pg);
        if( rc==SQLITE_OK ) fillPattern(sqlite3PagerGetData(pg), off, len, seed);
        sqlite3PagerUnref(pg);
      }
      printf("write %u %d %d %u\t-\t", pgno, off, len, seed);
      printState(p, rc);
    }else if( k<60 ){
      if( p->eState>=PAGER_WRITER_LOCKED && p->eState!=PAGER_ERROR ){
        rc = sqlite3PagerCommitPhaseOne(p, 0, 0);
        if( rc==SQLITE_OK ) rc = sqlite3PagerCommitPhaseTwo(p);
        nSp = 0;
        printf("commit\t-\t");
        printState(p, rc);
      }
    }else if( k<65 ){
      if( p->eState>=PAGER_WRITER_LOCKED ){
        rc = sqlite3PagerRollback(p);
        nSp = 0;
        printf("rollback\t-\t");
        printState(p, rc);
      }
    }else if( k<72 ){
      if( p->eState>=PAGER_WRITER_LOCKED && p->eState!=PAGER_ERROR ){
        rc = sqlite3PagerOpenSavepoint(p, nSp+1);
        if( rc==SQLITE_OK ) nSp++;
        printf("savepoint %d\t-\t", nSp);
        printState(p, rc);
      }
    }else if( k<78 ){
      if( nSp>0 && p->eState!=PAGER_ERROR ){
        int i = rndN(nSp);
        int op = rndN(2) ? SAVEPOINT_ROLLBACK : SAVEPOINT_RELEASE;
        rc = sqlite3PagerSavepoint(p, op, i);
        nSp = (op==SAVEPOINT_RELEASE) ? i : i+1;
        printf("spop %d %d\t-\t", op, i);
        printState(p, rc);
      }
    }else if( k<80 ){
      if( p->eState>=PAGER_WRITER_CACHEMOD && p->eState!=PAGER_ERROR
       && nSp==0 && p->dbSize>2 ){
        Pgno n = 2 + rndN(p->dbSize-1);
        if( n<p->dbSize ){
          /* As in auto-vacuum, page 1 is always written too. */
          rc = sqlite3PagerWrite(pg1);
          if( rc==SQLITE_OK ) sqlite3PagerTruncateImage(p, n);
          printf("truncate %u\t-\t", n);
          printState(p, rc);
        }
      }
    }else if( k<88 ){
      /* End the read (and any write) transaction. */
      if( p->eState>=PAGER_WRITER_LOCKED && p->eState!=PAGER_ERROR ){
        rc = sqlite3PagerCommitPhaseOne(p, 0, 0);
        if( rc==SQLITE_OK ) rc = sqlite3PagerCommitPhaseTwo(p);
        nSp = 0;
        printf("commit\t-\t");
        printState(p, rc);
      }
      sqlite3PagerUnrefPageOne(pg1);
      pg1 = 0;
      printf("end\t-\t");
      printState(p, 0);
    }else if( k<92 ){
      /* Crash: copy the files as they are now and recover the copy. */
      copyFile(zDb, zCrash);
      copyFile(zJrnl, zCrashJ);
      copyFile(zWal, zCrashW);
      unlink(zCrashS);
      printf("crash\t");
      crashCheck(szPage, jm==PAGER_JOURNALMODE_WAL);
    }else if( k<97 ){
      if( p->eState>=PAGER_WRITER_CACHEMOD && p->eState!=PAGER_ERROR ){
        rc = sqlite3PagerFlush(p);
        printf("flush\t-\t");
        printState(p, rc);
      }
    }else{
      int n = 2 + rndN(30);
      sqlite3PagerSetCachesize(p, n);
      printf("cachesize %d\t-\t", n);
      printState(p, 0);
    }
  }
  if( pg1 ){
    sqlite3PagerUnrefPageOne(pg1);
    pg1 = 0;
  }
  rc = sqlite3PagerClose(p, gDb);
  printf("close\t-\t");
  printState(0, rc);
}

int main(int argc, char **argv){
  int i, nScen;
  if( argc<2 ){ fprintf(stderr, "usage: %s DIR [N]\n", argv[0]); return 1; }
  nScen = argc>2 ? atoi(argv[2]) : 200;
  sqlite3_snprintf(sizeof(zDir), zDir, "%s", argv[1]);
  sqlite3_snprintf(sizeof(zDb), zDb, "%s/p.db", zDir);
  sqlite3_snprintf(sizeof(zJrnl), zJrnl, "%s/p.db-journal", zDir);
  sqlite3_snprintf(sizeof(zWal), zWal, "%s/p.db-wal", zDir);
  sqlite3_snprintf(sizeof(zShm), zShm, "%s/p.db-shm", zDir);
  sqlite3_snprintf(sizeof(zCrash), zCrash, "%s/c.db", zDir);
  sqlite3_snprintf(sizeof(zCrashJ), zCrashJ, "%s/c.db-journal", zDir);
  sqlite3_snprintf(sizeof(zCrashW), zCrashW, "%s/c.db-wal", zDir);
  sqlite3_snprintf(sizeof(zCrashS), zCrashS, "%s/c.db-shm", zDir);
  sqlite3_initialize();
  sqlite3_test_control(SQLITE_TESTCTRL_PRNG_SEED, 0x5eed, (sqlite3*)0);
  sqlite3_open(":memory:", &gDb);
  for(i=0; i<nScen; i++) scenario(i);
  sqlite3_close(gDb);
  return 0;
}
