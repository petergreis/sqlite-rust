/*
** Golden data for the page cache (pcache.c + pcache1.c).
**
** Built against the SQLite amalgamation (#include "sqlite3.c"), so the
** real internal functions are called.  Runs random operation sequences
** on a PCache, the way the pager uses it, and prints after every
** operation its result and the complete observable state:
**
**   n=<pages in cache> r=<total refs> e=<eCreate> s=<pSynced pgno|->
**   d=<dirty list, pDirty order> l=<LRU list, newest first>
**   h=<resident pages, ascending>
**
** Line format (tab separated):  <op> <a> <b>  <result>  <state>
** Scenario header:               # <purgeable> <szPage> <szExtra>
**
** Usage: pcache_golden > crates/sqlite3/tests/data/pcache.txt
*/
#include "sqlite3.c"

static unsigned long long rngState = 0x9E3779B97F4A7C15ULL;
static unsigned rnd(void){
  rngState ^= rngState << 13; rngState ^= rngState >> 7; rngState ^= rngState << 17;
  return (unsigned)(rngState >> 11);
}
static unsigned rndN(unsigned n){ return rnd() % n; }

#define MAXREF 400
static PgHdr *aRef[MAXREF];   /* references held, with repeats */
static int nRefHeld = 0;
static char zStress[64];      /* what the stress callback did */

/* Like pagerStress(): write the page out (make it clean), except that
** some pages refuse (SQLITE_BUSY, as when a lock cannot be obtained). */
static int xStress(void *pArg, PgHdr *p){
  (void)pArg;
  if( (p->pgno % 5)==0 ){
    sqlite3_snprintf(sizeof(zStress), zStress, "busy%u", p->pgno);
    return SQLITE_BUSY;
  }
  sqlite3_snprintf(sizeof(zStress), zStress, "spill%u", p->pgno);
  sqlite3PcacheMakeClean(p);
  return SQLITE_OK;
}

static int cmpU(const void *a, const void *b){
  unsigned x = *(const unsigned*)a, y = *(const unsigned*)b;
  return x<y ? -1 : x>y;
}

static void printState(PCache *p){
  PCache1 *p1 = (PCache1*)p->pCache;
  PgHdr *pg;
  PgHdr1 *q;
  unsigned aKey[5000]; unsigned nKey = 0, h;
  printf("n=%d r=%lld e=%d s=", sqlite3PcachePagecount(p), sqlite3PcacheRefCount(p),
         p->eCreate);
  if( p->pSynced ) printf("%u", p->pSynced->pgno); else printf("-");
  printf(" d=");
  for(pg=p->pDirty; pg; pg=pg->pDirtyNext) printf("%u%s", pg->pgno, pg->pDirtyNext?",":"");
  printf(" l=");
  for(q=p1->pGroup->lru.pLruNext; q && !q->isAnchor; q=q->pLruNext){
    printf("%u%s", q->iKey, q->pLruNext->isAnchor ? "" : ",");
  }
  for(h=0; h<p1->nHash; h++){
    for(q=p1->apHash[h]; q; q=q->pNext) aKey[nKey++] = q->iKey;
  }
  qsort(aKey, nKey, sizeof(unsigned), cmpU);
  printf(" h=");
  for(h=0; h<nKey; h++) printf("%u%s", aKey[h], h+1<nKey?",":"");
  printf("\n");
}

static int heldPgno(Pgno pgno){
  int i;
  for(i=0; i<nRefHeld; i++) if( aRef[i]->pgno==pgno ) return 1;
  return 0;
}
static void forget(int i){
  aRef[i] = aRef[--nRefHeld];
}

static void scenario(int nStep){
  PCache *p = sqlite3MallocZero(sqlite3PcacheSize());
  int bPurgeable = rndN(10)!=0;
  static const int aSz[] = {512, 1024, 4096};
  int szPage = aSz[rndN(3)];
  int szExtra = 8 + 8*rndN(17);
  int maxPg = 8 + rndN(60);
  int step;
  nRefHeld = 0;
  sqlite3PcacheOpen(szPage, szExtra, bPurgeable, xStress, 0, p);
  printf("# %d %d %d\n", bPurgeable, szPage, szExtra);
  for(step=0; step<nStep; step++){
    unsigned k = rndN(100);
    zStress[0] = 0;
    if( k<30 ){
      /* Fetch, the way getPageNormal() does. */
      Pgno pgno = 1 + rndN(maxPg);
      int create = rndN(4)!=0;
      sqlite3_pcache_page *pBase;
      if( nRefHeld>=MAXREF ){ create = 0; pgno = 1; }
      printf("fetch %u %d\t", pgno, create);
      pBase = sqlite3PcacheFetch(p, pgno, create ? 3 : 0);
      if( pBase==0 && create ){
        int rc;
        pBase = 0;
        rc = sqlite3PcacheFetchStress(p, pgno, &pBase);
        if( rc!=SQLITE_OK || pBase==0 ){
          printf("nomem%s%s\t", zStress[0]?"/":"", zStress);
          printState(p);
          continue;
        }
      }
      if( pBase==0 ){
        printf("miss\t");
      }else{
        PgHdr *pg = sqlite3PcacheFetchFinish(p, pgno, pBase);
        int isNew = pg->pPager==0;
        pg->pPager = (Pager*)1;   /* as the pager marks initialised pages */
        aRef[nRefHeld++] = pg;
        printf("%s%s%s\t", isNew?"new":"hit", zStress[0]?"/":"", zStress);
      }
    }else if( k<55 ){
      if( nRefHeld==0 ){ printf("release - -\tnone\t"); }
      else{
        int i = rndN(nRefHeld);
        printf("release %u %d\tok\t", aRef[i]->pgno, i);
        sqlite3PcacheRelease(aRef[i]);
        forget(i);
      }
    }else if( k<60 ){
      if( nRefHeld==0 ){ printf("ref - -\tnone\t"); }
      else{
        int i = rndN(nRefHeld);
        printf("ref %u %d\tok\t", aRef[i]->pgno, i);
        sqlite3PcacheRef(aRef[i]);
        aRef[nRefHeld++] = aRef[i];
      }
    }else if( k<70 ){
      if( nRefHeld==0 ){ printf("dirty - -\tnone\t"); }
      else{
        int i = rndN(nRefHeld);
        printf("dirty %u -\tok\t", aRef[i]->pgno);
        sqlite3PcacheMakeDirty(aRef[i]);
      }
    }else if( k<74 ){
      int i;
      for(i=0; i<nRefHeld && !(aRef[i]->flags & PGHDR_DIRTY); i++);
      if( i==nRefHeld ){ printf("clean - -\tnone\t"); }
      else{
        printf("clean %u -\tok\t", aRef[i]->pgno);
        sqlite3PcacheMakeClean(aRef[i]);
      }
    }else if( k<78 ){
      int i;
      for(i=0; i<nRefHeld && !(aRef[i]->flags & PGHDR_DIRTY); i++);
      if( i==nRefHeld ){ printf("needsync - -\tnone\t"); }
      else{
        printf("needsync %u -\tok\t", aRef[i]->pgno);
        aRef[i]->flags |= PGHDR_NEED_SYNC;
      }
    }else if( k<80 ){
      int i;
      for(i=0; i<nRefHeld && !(aRef[i]->flags & PGHDR_DIRTY); i++);
      if( i==nRefHeld ){ printf("dontwrite - -\tnone\t"); }
      else{
        printf("dontwrite %u -\tok\t", aRef[i]->pgno);
        aRef[i]->flags |= PGHDR_DONT_WRITE;
      }
    }else if( k<83 ){
      /* Drop needs exactly one reference. */
      int i, j, c;
      for(i=0; i<nRefHeld; i++){
        for(c=0, j=0; j<nRefHeld; j++) c += aRef[j]==aRef[i];
        if( c==1 ) break;
      }
      if( i==nRefHeld ){ printf("drop - -\tnone\t"); }
      else{
        printf("drop %u %d\tok\t", aRef[i]->pgno, i);
        sqlite3PcacheDrop(aRef[i]);
        forget(i);
      }
    }else if( k<86 ){
      Pgno to = 1 + rndN(maxPg);
      if( nRefHeld==0 || heldPgno(to) ){ printf("move - -\tnone\t"); }
      else{
        int i = rndN(nRefHeld);
        if( aRef[i]->pgno==to ){ printf("move - -\tnone\t"); }
        else{
          printf("move %u %u\tok\t", aRef[i]->pgno, to);
          sqlite3PcacheMove(aRef[i], to);
        }
      }
    }else if( k<88 ){
      /* Truncate only above every referenced page (or to 0 keeping 1). */
      Pgno to = rndN(maxPg), mx = 0;
      int i;
      for(i=0; i<nRefHeld; i++) if( aRef[i]->pgno>mx ) mx = aRef[i]->pgno;
      if( to==0 && mx>1 ) to = mx;
      if( to!=0 && to<mx ) to = mx;
      printf("truncate %u -\tok\t", to);
      sqlite3PcacheTruncate(p, to);
    }else if( k<89 ){
      printf("cleanall - -\tok\t");
      sqlite3PcacheCleanAll(p);
    }else if( k<90 ){
      printf("clearwritable - -\tok\t");
      sqlite3PcacheClearWritable(p);
    }else if( k<91 ){
      printf("clearsync - -\tok\t");
      sqlite3PcacheClearSyncFlags(p);
    }else if( k<93 ){
      int n = (int)rndN(50) - 10;
      if( n<0 ) n *= 3;   /* negative: KiB */
      printf("cachesize %d -\t%d\t", n, (sqlite3PcacheSetCachesize(p, n),
                                         numberOfCachePages(p)));
    }else if( k<95 ){
      int n = (int)rndN(40) - 10;
      printf("spillsize %d -\t%d\t", n, sqlite3PcacheSetSpillsize(p, n));
    }else if( k<96 ){
      printf("shrink - -\tok\t");
      sqlite3PcacheShrink(p);
    }else if( k<97 ){
      int i;
      for(i=0; i<nRefHeld; i++) sqlite3PcacheRelease(aRef[i]);
      nRefHeld = 0;
      printf("releaseall - -\tok\t");
    }else if( k<98 ){
      if( nRefHeld==0 && p->pDirty==0 ){
        int sz = aSz[rndN(3)];
        printf("pagesize %d -\t%d\t", sz, sqlite3PcacheSetPageSize(p, sz));
      }else{
        printf("pagesize - -\tnone\t");
      }
    }else if( k<99 ){
      PgHdr *pg = sqlite3PcacheDirtyList(p);
      printf("dirtylist - -\t");
      if( pg==0 ) printf("-");
      for(; pg; pg=pg->pDirty) printf("%u%s", pg->pgno, pg->pDirty?",":"");
      printf("\t");
    }else{
      printf("percent - -\t%d\t", sqlite3PCachePercentDirty(p));
    }
    printState(p);
  }
  {
    int i;
    for(i=0; i<nRefHeld; i++) sqlite3PcacheRelease(aRef[i]);
    nRefHeld = 0;
  }
  sqlite3PcacheCleanAll(p);
  sqlite3PcacheClose(p);
  sqlite3_free(p);
}

int main(int argc, char **argv){
  int i, nScenario = argc>1 ? atoi(argv[1]) : 150;
  sqlite3_initialize();
  for(i=0; i<nScenario; i++) scenario(250 + rndN(250));
  return 0;
}
