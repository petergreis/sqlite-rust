/*
** testvfs for the C server: src/test_vfs.c with the Tcl parts replaced by
** the harness protocol.  The VFS passes I/O to the VFS that was the
** default when it was made, keeps its own shared memory, injects faults,
** and calls the TCL script (on the harness side) for the methods in its
** filter:
**
**   server -> TCL:  "vfs NAME METHOD ARG..."   (ARGs as text)
**   TCL -> server:  "ret t<result>"
**
** The requests that make and drive one ("tvfs_new", "tvfs ...") are in
** tvfsRequest().  #included by server.c.
*/

#define TESTVFS_SHMOPEN_MASK      0x00000001
#define TESTVFS_SHMLOCK_MASK      0x00000010
#define TESTVFS_SHMMAP_MASK       0x00000020
#define TESTVFS_SHMBARRIER_MASK   0x00000040
#define TESTVFS_SHMCLOSE_MASK     0x00000080
#define TESTVFS_OPEN_MASK         0x00000100
#define TESTVFS_SYNC_MASK         0x00000200
#define TESTVFS_DELETE_MASK       0x00000400
#define TESTVFS_CLOSE_MASK        0x00000800
#define TESTVFS_WRITE_MASK        0x00001000
#define TESTVFS_TRUNCATE_MASK     0x00002000
#define TESTVFS_ACCESS_MASK       0x00004000
#define TESTVFS_FULLPATHNAME_MASK 0x00008000
#define TESTVFS_READ_MASK         0x00010000
#define TESTVFS_UNLOCK_MASK       0x00020000
#define TESTVFS_LOCK_MASK         0x00040000
#define TESTVFS_CKLOCK_MASK       0x00080000
#define TESTVFS_FCNTL_MASK        0x00100000
#define TESTVFS_SLEEP_MASK        0x00200000
#define TESTVFS_ALL_MASK          0x003FFFFF

#define TESTVFS_MAX_PAGES 1024

typedef struct Testvfs Testvfs;
typedef struct TestvfsBuffer TestvfsBuffer;
typedef struct TestvfsFile TestvfsFile;
typedef struct TestvfsFd TestvfsFd;
typedef struct TestFaultInject TestFaultInject;

struct TestvfsFile {
  sqlite3_file base;
  TestvfsFd *pFd;
};

struct TestvfsFd {
  sqlite3_vfs *pVfs;
  const char *zFilename;
  sqlite3_file *pReal;
  char *zShmId;                   /* Result of the xOpen script ("anon") */
  TestvfsBuffer *pShm;
  unsigned int excllock;
  unsigned int sharedlock;
  TestvfsFd *pNext;
};

#define FAULT_INJECT_NONE       0
#define FAULT_INJECT_TRANSIENT  1
#define FAULT_INJECT_PERSISTENT 2

struct TestFaultInject {
  int iCnt;
  int eFault;
  int nFail;
};

struct Testvfs {
  char *zName;
  sqlite3_vfs *pParent;
  sqlite3_vfs *pVfs;
  int hasScript;
  TestvfsBuffer *pBuffer;
  int isNoshm;
  int isFullshm;
  int mask;
  TestFaultInject ioerr_err;
  TestFaultInject full_err;
  TestFaultInject cantopen_err;
  int iDevchar;
  int iSectorsize;
  char *zResult;                  /* The last script's result */
  Testvfs *pNextVfs;
};

struct TestvfsBuffer {
  char *zFile;
  int pgsz;
  unsigned char *aPage[TESTVFS_MAX_PAGES];
  TestvfsFd *pFile;
  TestvfsBuffer *pNext;
};

static Testvfs *pAllTvfs = 0;

/* TVFS_TRACE=FILE: log the calls that count towards injected faults (to
** compare with the port's, which tclreplay prints with TVFS_TRACE set). */
static FILE *tvfsTrace(void){
  static FILE *f = 0;
  if( !f && getenv("TVFS_TRACE") ) f = fopen(getenv("TVFS_TRACE"), "a");
  return f;
}

#define tvfsGetFd(pFile) (((TestvfsFile *)pFile)->pFd)
#define PARENTVFS(x) (((Testvfs *)((x)->pAppData))->pParent)

static int tvfsResultCode(Testvfs *p, int *pRc){
  static const struct { int eCode; const char *zCode; } aCode[] = {
    { SQLITE_OK,       "SQLITE_OK"     },
    { SQLITE_ERROR,    "SQLITE_ERROR"  },
    { SQLITE_IOERR,    "SQLITE_IOERR"  },
    { SQLITE_LOCKED,   "SQLITE_LOCKED" },
    { SQLITE_BUSY,     "SQLITE_BUSY"   },
    { SQLITE_READONLY, "SQLITE_READONLY"   },
    { SQLITE_READONLY_CANTINIT, "SQLITE_READONLY_CANTINIT"   },
    { SQLITE_NOTFOUND, "SQLITE_NOTFOUND"   },
    { -1,              "SQLITE_OMIT"   },
  };
  const char *z = p->zResult ? p->zResult : "";
  for(int i=0; i<(int)(sizeof(aCode)/sizeof(aCode[0])); i++){
    if( 0==strcmp(z, aCode[i].zCode) ){ *pRc = aCode[i].eCode; return 1; }
  }
  return 0;
}

static int tvfsInjectFault(TestFaultInject *p){
  int ret = 0;
  if( tvfsTrace() && p->eFault ) fprintf(tvfsTrace(), "TVFS inject cnt=%d\n", p->iCnt);
  if( p->eFault ){
    p->iCnt--;
    if( p->iCnt==0 || (p->iCnt<0 && p->eFault==FAULT_INJECT_PERSISTENT ) ){
      ret = 1;
      p->nFail++;
    }
  }
  return ret;
}
static int tvfsInjectIoerr(Testvfs *p){ return tvfsInjectFault(&p->ioerr_err); }
static int tvfsInjectFullerr(Testvfs *p){ return tvfsInjectFault(&p->full_err); }
static int tvfsInjectCantopenerr(Testvfs *p){ return tvfsInjectFault(&p->cantopen_err); }

/* Run the script: "vfs NAME METHOD ARG..." (NULL ends the arguments). */
static void tvfsExecTcl(Testvfs *p, const char *zMethod, ...){
  if( tvfsTrace() ) fflush(tvfsTrace());
  Frame o = {0}, r = {0};
  va_list ap;
  const char *z;
  fr_str(&o,"vfs"); fr_str(&o,p->zName); fr_str(&o,zMethod);
  va_start(ap, zMethod);
  while( (z = va_arg(ap, const char*))!=0 ) fr_str(&o, z);
  va_end(ap);
  send(&o); fr_free(&o);
  free(p->zResult); p->zResult = 0;
  if( serve(&r) && r.n>1 && !strcmp(r.z[0],"ret") ){
    p->zResult = strdup(r.z[1]+1);
  }else{
    p->zResult = strdup("");
  }
  fr_free(&r);
}

static const char *tvfsId(TestvfsFd *pFd){ return pFd->zShmId ? pFd->zShmId : ""; }
static const char *tvfsName(TestvfsFd *pFd){ return pFd->zFilename ? pFd->zFilename : ""; }

static int tvfsClose(sqlite3_file *pFile){
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)pFd->pVfs->pAppData;
  if( p->hasScript && p->mask&TESTVFS_CLOSE_MASK ){
    tvfsExecTcl(p, "xClose", tvfsName(pFd), tvfsId(pFd), (char*)0);
  }
  free(pFd->zShmId); pFd->zShmId = 0;
  if( pFile->pMethods ) free((void*)pFile->pMethods);
  if( pFd->pReal->pMethods ) pFd->pReal->pMethods->xClose(pFd->pReal);
  free(pFd);
  ((TestvfsFile*)pFile)->pFd = 0;
  return SQLITE_OK;
}

static int tvfsRead(sqlite3_file *pFile, void *zBuf, int iAmt, sqlite3_int64 iOfst){
  int rc = SQLITE_OK;
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)pFd->pVfs->pAppData;
  if( p->hasScript && p->mask&TESTVFS_READ_MASK ){
    tvfsExecTcl(p, "xRead", tvfsName(pFd), tvfsId(pFd), (char*)0);
    tvfsResultCode(p, &rc);
  }
  if( rc==SQLITE_OK && p->mask&TESTVFS_READ_MASK && tvfsInjectIoerr(p) ) rc = SQLITE_IOERR;
  if( rc==SQLITE_OK ) rc = pFd->pReal->pMethods->xRead(pFd->pReal, zBuf, iAmt, iOfst);
  return rc;
}

static int tvfsWrite(sqlite3_file *pFile, const void *zBuf, int iAmt, sqlite3_int64 iOfst){
  int rc = SQLITE_OK;
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)pFd->pVfs->pAppData;
  if( p->hasScript && p->mask&TESTVFS_WRITE_MASK ){
    char zOfst[32], zAmt[32];
    snprintf(zOfst, sizeof zOfst, "%lld", (long long)iOfst);
    snprintf(zAmt, sizeof zAmt, "%d", iAmt);
    tvfsExecTcl(p, "xWrite", tvfsName(pFd), tvfsId(pFd), zOfst, zAmt, (char*)0);
    tvfsResultCode(p, &rc);
    if( rc<0 ) return SQLITE_OK;
  }
  if( tvfsTrace() ) fprintf(tvfsTrace(), "TVFS xWrite %s %lld %d\n", tvfsName(pFd), (long long)iOfst, iAmt);
  if( rc==SQLITE_OK && tvfsInjectFullerr(p) ) rc = SQLITE_FULL;
  if( rc==SQLITE_OK && p->mask&TESTVFS_WRITE_MASK && tvfsInjectIoerr(p) ) rc = SQLITE_IOERR;
  if( rc==SQLITE_OK ) rc = pFd->pReal->pMethods->xWrite(pFd->pReal, zBuf, iAmt, iOfst);
  return rc;
}

static int tvfsTruncate(sqlite3_file *pFile, sqlite3_int64 size){
  int rc = SQLITE_OK;
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)pFd->pVfs->pAppData;
  if( p->hasScript && p->mask&TESTVFS_TRUNCATE_MASK ){
    tvfsExecTcl(p, "xTruncate", tvfsName(pFd), tvfsId(pFd), (char*)0);
    tvfsResultCode(p, &rc);
  }
  if( rc==SQLITE_OK ) rc = pFd->pReal->pMethods->xTruncate(pFd->pReal, size);
  return rc;
}

static int tvfsSync(sqlite3_file *pFile, int flags){
  int rc = SQLITE_OK;
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)pFd->pVfs->pAppData;
  if( p->hasScript && p->mask&TESTVFS_SYNC_MASK ){
    const char *zFlags = "";
    switch( flags ){
      case SQLITE_SYNC_NORMAL: zFlags = "normal"; break;
      case SQLITE_SYNC_FULL: zFlags = "full"; break;
      case SQLITE_SYNC_NORMAL|SQLITE_SYNC_DATAONLY: zFlags = "normal|dataonly"; break;
      case SQLITE_SYNC_FULL|SQLITE_SYNC_DATAONLY: zFlags = "full|dataonly"; break;
    }
    tvfsExecTcl(p, "xSync", tvfsName(pFd), tvfsId(pFd), zFlags, (char*)0);
    tvfsResultCode(p, &rc);
  }
  if( tvfsTrace() ) fprintf(tvfsTrace(), "TVFS xSync %s %d\n", tvfsName(pFd), flags);
  if( rc==SQLITE_OK && tvfsInjectFullerr(p) ) rc = SQLITE_FULL;
  if( rc==SQLITE_OK ) rc = pFd->pReal->pMethods->xSync(pFd->pReal, flags);
  return rc;
}

static int tvfsFileSize(sqlite3_file *pFile, sqlite3_int64 *pSize){
  TestvfsFd *pFd = tvfsGetFd(pFile);
  return pFd->pReal->pMethods->xFileSize(pFd->pReal, pSize);
}

static int tvfsLock(sqlite3_file *pFile, int eLock){
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)pFd->pVfs->pAppData;
  if( p->hasScript && p->mask&TESTVFS_LOCK_MASK ){
    char zLock[30];
    snprintf(zLock, sizeof zLock, "%d", eLock);
    tvfsExecTcl(p, "xLock", tvfsName(pFd), zLock, (char*)0);
  }
  if( p->mask&TESTVFS_LOCK_MASK && tvfsInjectIoerr(p) ) return SQLITE_IOERR_LOCK;
  return pFd->pReal->pMethods->xLock(pFd->pReal, eLock);
}

static int tvfsUnlock(sqlite3_file *pFile, int eLock){
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)pFd->pVfs->pAppData;
  if( p->hasScript && p->mask&TESTVFS_UNLOCK_MASK ){
    char zLock[30];
    snprintf(zLock, sizeof zLock, "%d", eLock);
    tvfsExecTcl(p, "xUnlock", tvfsName(pFd), zLock, (char*)0);
  }
  if( p->mask&TESTVFS_UNLOCK_MASK && tvfsInjectIoerr(p) ) return SQLITE_IOERR_UNLOCK;
  return pFd->pReal->pMethods->xUnlock(pFd->pReal, eLock);
}

static int tvfsCheckReservedLock(sqlite3_file *pFile, int *pResOut){
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)pFd->pVfs->pAppData;
  if( p->hasScript && p->mask&TESTVFS_CKLOCK_MASK ){
    tvfsExecTcl(p, "xCheckReservedLock", tvfsName(pFd), (char*)0);
  }
  return pFd->pReal->pMethods->xCheckReservedLock(pFd->pReal, pResOut);
}

static int tvfsFileControl(sqlite3_file *pFile, int op, void *pArg){
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)pFd->pVfs->pAppData;
  if( op==SQLITE_FCNTL_PRAGMA ){
    char **argv = (char**)pArg;
    if( sqlite3_stricmp(argv[1],"error")==0 ){
      int rc = SQLITE_ERROR;
      if( argv[2] ){
        const char *z = argv[2];
        int x = atoi(z);
        if( x ){
          rc = x;
          while( z[0]>='0' && z[0]<='9' ){ z++; }
          while( z[0]==' ' || (z[0]>='\t' && z[0]<='\r') ){ z++; }
        }
        if( z[0] ) argv[0] = sqlite3_mprintf("%s", z);
      }
      return rc;
    }
    if( sqlite3_stricmp(argv[1], "filename")==0 ){
      argv[0] = sqlite3_mprintf("%s", tvfsName(pFd));
      return SQLITE_OK;
    }
  }
  if( p->hasScript && (p->mask&TESTVFS_FCNTL_MASK) ){
    static const struct { int iFnctl; const char *zFnctl; } aF[] = {
      { SQLITE_FCNTL_BEGIN_ATOMIC_WRITE, "BEGIN_ATOMIC_WRITE" },
      { SQLITE_FCNTL_COMMIT_ATOMIC_WRITE, "COMMIT_ATOMIC_WRITE" },
      { SQLITE_FCNTL_ZIPVFS, "ZIPVFS" },
    };
    int i;
    for(i=0; i<3; i++){
      if( op==aF[i].iFnctl ) break;
    }
    if( i<3 ){
      int rc = 0;
      tvfsExecTcl(p, "xFileControl", tvfsName(pFd), aF[i].zFnctl, (char*)0);
      tvfsResultCode(p, &rc);
      if( rc ) return (rc<0 ? SQLITE_OK : rc);
    }
  }
  return pFd->pReal->pMethods->xFileControl(pFd->pReal, op, pArg);
}

static int tvfsSectorSize(sqlite3_file *pFile){
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)pFd->pVfs->pAppData;
  if( p->iSectorsize>=0 ) return p->iSectorsize;
  return pFd->pReal->pMethods->xSectorSize(pFd->pReal);
}

static int tvfsDeviceCharacteristics(sqlite3_file *pFile){
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)pFd->pVfs->pAppData;
  if( p->iDevchar>=0 ) return p->iDevchar;
  return pFd->pReal->pMethods->xDeviceCharacteristics(pFd->pReal);
}

static int tvfsShmOpen(sqlite3_file *pFile){
  int rc = SQLITE_OK;
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)pFd->pVfs->pAppData;
  TestvfsBuffer *pBuffer;
  free(p->zResult); p->zResult = 0;
  if( p->hasScript && p->mask&TESTVFS_SHMOPEN_MASK ){
    tvfsExecTcl(p, "xShmOpen", tvfsName(pFd), (char*)0);
    if( tvfsResultCode(p, &rc) ){
      if( rc!=SQLITE_OK ) return rc;
    }
  }
  if( p->mask&TESTVFS_SHMOPEN_MASK && tvfsInjectIoerr(p) ) return SQLITE_IOERR;
  for(pBuffer=p->pBuffer; pBuffer; pBuffer=pBuffer->pNext){
    if( 0==strcmp(tvfsName(pFd), pBuffer->zFile) ) break;
  }
  if( !pBuffer ){
    pBuffer = (TestvfsBuffer *)calloc(1, sizeof(TestvfsBuffer));
    pBuffer->zFile = strdup(tvfsName(pFd));
    pBuffer->pNext = p->pBuffer;
    p->pBuffer = pBuffer;
  }
  pFd->pNext = pBuffer->pFile;
  pBuffer->pFile = pFd;
  pFd->pShm = pBuffer;
  return rc;
}

static void tvfsAllocPage(TestvfsBuffer *p, int iPage, int pgsz){
  if( p->aPage[iPage]==0 ){
    p->aPage[iPage] = (unsigned char *)calloc(1, pgsz);
    p->pgsz = pgsz;
  }
}

static int tvfsShmMap(sqlite3_file *pFile, int iPage, int pgsz, int isWrite, void volatile **pp){
  int rc = SQLITE_OK;
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)(pFd->pVfs->pAppData);
  if( p->isFullshm ){
    sqlite3_file *pReal = pFd->pReal;
    return pReal->pMethods->xShmMap(pReal, iPage, pgsz, isWrite, pp);
  }
  if( 0==pFd->pShm ){
    rc = tvfsShmOpen(pFile);
    if( rc!=SQLITE_OK ) return rc;
  }
  if( p->hasScript && p->mask&TESTVFS_SHMMAP_MASK ){
    char zArg[64];
    snprintf(zArg, sizeof zArg, "%d %d %d", iPage, pgsz, isWrite);
    tvfsExecTcl(p, "xShmMap", pFd->pShm->zFile, tvfsId(pFd), zArg, (char*)0);
    tvfsResultCode(p, &rc);
  }
  if( rc==SQLITE_OK && p->mask&TESTVFS_SHMMAP_MASK && tvfsInjectIoerr(p) ) rc = SQLITE_IOERR;
  if( rc==SQLITE_OK && isWrite && !pFd->pShm->aPage[iPage] ){
    tvfsAllocPage(pFd->pShm, iPage, pgsz);
  }
  if( rc==SQLITE_OK || rc==SQLITE_READONLY ){
    *pp = (void volatile *)pFd->pShm->aPage[iPage];
  }
  return rc;
}

static int tvfsShmLock(sqlite3_file *pFile, int ofst, int n, int flags){
  int rc = SQLITE_OK;
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)(pFd->pVfs->pAppData);
  if( p->isFullshm ){
    sqlite3_file *pReal = pFd->pReal;
    return pReal->pMethods->xShmLock(pReal, ofst, n, flags);
  }
  if( p->hasScript && p->mask&TESTVFS_SHMLOCK_MASK ){
    char zLock[80];
    snprintf(zLock, sizeof zLock, "%d %d %s %s", ofst, n,
             (flags & SQLITE_SHM_LOCK) ? "lock" : "unlock",
             (flags & SQLITE_SHM_SHARED) ? "shared" : "exclusive");
    tvfsExecTcl(p, "xShmLock", pFd->pShm->zFile, tvfsId(pFd), zLock, (char*)0);
    tvfsResultCode(p, &rc);
  }
  if( rc==SQLITE_OK && p->mask&TESTVFS_SHMLOCK_MASK && tvfsInjectIoerr(p) ) rc = SQLITE_IOERR;
  if( rc==SQLITE_OK ){
    int isLock = (flags & SQLITE_SHM_LOCK);
    int isExcl = (flags & SQLITE_SHM_EXCLUSIVE);
    unsigned int mask = (((1<<n)-1) << ofst);
    if( isLock ){
      TestvfsFd *p2;
      for(p2=pFd->pShm->pFile; p2; p2=p2->pNext){
        if( p2==pFd ) continue;
        if( (p2->excllock&mask) || (isExcl && p2->sharedlock&mask) ){
          rc = SQLITE_BUSY;
          break;
        }
      }
      if( rc==SQLITE_OK ){
        if( isExcl )  pFd->excllock |= mask;
        if( !isExcl ) pFd->sharedlock |= mask;
      }
    }else{
      if( isExcl )  pFd->excllock &= (~mask);
      if( !isExcl ) pFd->sharedlock &= (~mask);
    }
  }
  return rc;
}

static void tvfsShmBarrier(sqlite3_file *pFile){
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)(pFd->pVfs->pAppData);
  if( p->hasScript && p->mask&TESTVFS_SHMBARRIER_MASK ){
    const char *z = pFd->pShm ? pFd->pShm->zFile : "";
    tvfsExecTcl(p, "xShmBarrier", z, tvfsId(pFd), (char*)0);
  }
  if( p->isFullshm ){
    sqlite3_file *pReal = pFd->pReal;
    pReal->pMethods->xShmBarrier(pReal);
  }
}

static int tvfsShmUnmap(sqlite3_file *pFile, int deleteFlag){
  int rc = SQLITE_OK;
  TestvfsFd *pFd = tvfsGetFd(pFile);
  Testvfs *p = (Testvfs *)(pFd->pVfs->pAppData);
  TestvfsBuffer *pBuffer = pFd->pShm;
  TestvfsFd **ppFd;
  if( p->isFullshm ){
    sqlite3_file *pReal = pFd->pReal;
    return pReal->pMethods->xShmUnmap(pReal, deleteFlag);
  }
  if( !pBuffer ) return SQLITE_OK;
  if( p->hasScript && p->mask&TESTVFS_SHMCLOSE_MASK ){
    tvfsExecTcl(p, "xShmUnmap", pFd->pShm->zFile, tvfsId(pFd), (char*)0);
    tvfsResultCode(p, &rc);
  }
  for(ppFd=&pBuffer->pFile; *ppFd!=pFd; ppFd=&((*ppFd)->pNext));
  *ppFd = pFd->pNext;
  pFd->pNext = 0;
  if( pBuffer->pFile==0 ){
    TestvfsBuffer **pp;
    for(pp=&p->pBuffer; *pp!=pBuffer; pp=&((*pp)->pNext));
    *pp = (*pp)->pNext;
    for(int i=0; pBuffer->aPage[i]; i++) free(pBuffer->aPage[i]);
    free(pBuffer->zFile);
    free(pBuffer);
  }
  pFd->pShm = 0;
  return rc;
}

static int tvfsFetch(sqlite3_file *pFile, sqlite3_int64 iOfst, int iAmt, void **pp){
  TestvfsFd *pFd = tvfsGetFd(pFile);
  if( pFd->pReal->pMethods->iVersion<3 ){ *pp = 0; return SQLITE_OK; }
  return pFd->pReal->pMethods->xFetch(pFd->pReal, iOfst, iAmt, pp);
}
static int tvfsUnfetch(sqlite3_file *pFile, sqlite3_int64 iOfst, void *p){
  TestvfsFd *pFd = tvfsGetFd(pFile);
  if( pFd->pReal->pMethods->iVersion<3 ) return SQLITE_OK;
  return pFd->pReal->pMethods->xUnfetch(pFd->pReal, iOfst, p);
}

static const sqlite3_io_methods tvfs_io_methods = {
  3, tvfsClose, tvfsRead, tvfsWrite, tvfsTruncate, tvfsSync, tvfsFileSize,
  tvfsLock, tvfsUnlock, tvfsCheckReservedLock, tvfsFileControl,
  tvfsSectorSize, tvfsDeviceCharacteristics, tvfsShmMap, tvfsShmLock,
  tvfsShmBarrier, tvfsShmUnmap, tvfsFetch, tvfsUnfetch
};

/* A TCL list of WORDS (as Tcl_ListObj would print them, for the plain
** words the URI parameters are). */
static void tvfsListAppend(char **pz, const char *zWord){
  size_t n = *pz ? strlen(*pz) : 0;
  int brace = zWord[0]==0;
  for(const char *c=zWord; *c; c++){
    if( strchr(" \t\n\r{}[]$\"\\;", *c) ) brace = 1;
  }
  *pz = realloc(*pz, n + strlen(zWord) + 4);
  char *z = *pz + n;
  if( n ) *z++ = ' ';
  if( brace ) *z++ = '{';
  strcpy(z, zWord); z += strlen(zWord);
  if( brace ) *z++ = '}';
  *z = 0;
}

static int tvfsOpen(sqlite3_vfs *pVfs, const char *zName, sqlite3_file *pFile, int flags, int *pOutFlags){
  int rc;
  TestvfsFile *pTestfile = (TestvfsFile *)pFile;
  TestvfsFd *pFd;
  char *zId = 0;
  Testvfs *p = (Testvfs *)pVfs->pAppData;

  pFd = (TestvfsFd *)calloc(1, sizeof(TestvfsFd) + PARENTVFS(pVfs)->szOsFile);
  pFd->zFilename = zName;
  pFd->pVfs = pVfs;
  pFd->pReal = (sqlite3_file *)&pFd[1];
  memset(pTestfile, 0, sizeof(TestvfsFile));
  pTestfile->pFd = pFd;

  free(p->zResult); p->zResult = 0;
  if( p->hasScript && p->mask&TESTVFS_OPEN_MASK ){
    char *zArg = 0;
    if( flags&SQLITE_OPEN_MAIN_DB ){
      const char *z = &zName[strlen(zName)+1];
      while( *z ){
        tvfsListAppend(&zArg, z);
        z += strlen(z) + 1;
        tvfsListAppend(&zArg, z);
        z += strlen(z) + 1;
      }
    }
    tvfsExecTcl(p, "xOpen", zName ? zName : "", zArg ? zArg : "", (char*)0);
    free(zArg);
    if( tvfsResultCode(p, &rc) ){
      if( rc!=SQLITE_OK ) return rc;
    }else{
      zId = strdup(p->zResult);
    }
  }
  if( tvfsTrace() ) fprintf(tvfsTrace(), "TVFS xOpen %s %x\n", zName ? zName : "", flags);
  if( (p->mask&TESTVFS_OPEN_MASK) && tvfsInjectIoerr(p) ){ free(zId); return SQLITE_IOERR; }
  if( tvfsInjectCantopenerr(p) ){ free(zId); return SQLITE_CANTOPEN; }
  if( tvfsInjectFullerr(p) ){ free(zId); return SQLITE_FULL; }
  pFd->zShmId = zId ? zId : strdup("anon");
  free(p->zResult); p->zResult = 0;

  rc = PARENTVFS(pVfs)->xOpen(PARENTVFS(pVfs), zName, pFd->pReal, flags, pOutFlags);
  if( pFd->pReal->pMethods ){
    sqlite3_io_methods *pMethods = (sqlite3_io_methods *)malloc(sizeof(sqlite3_io_methods));
    memcpy(pMethods, &tvfs_io_methods, sizeof(sqlite3_io_methods));
    if( pVfs->iVersion<=1 ){
      memset(&pMethods->xShmMap, 0, sizeof(sqlite3_io_methods) - offsetof(sqlite3_io_methods, xShmMap));
    }
    pMethods->iVersion = pFd->pReal->pMethods->iVersion;
    if( pMethods->iVersion>pVfs->iVersion ) pMethods->iVersion = pVfs->iVersion;
    if( pVfs->iVersion>1 && p->isNoshm ){
      pMethods->xShmUnmap = 0;
      pMethods->xShmLock = 0;
      pMethods->xShmBarrier = 0;
      pMethods->xShmMap = 0;
    }
    pFile->pMethods = pMethods;
  }
  return rc;
}

static int tvfsDelete(sqlite3_vfs *pVfs, const char *zPath, int dirSync){
  int rc = SQLITE_OK;
  Testvfs *p = (Testvfs *)pVfs->pAppData;
  if( p->hasScript && p->mask&TESTVFS_DELETE_MASK ){
    char zSync[16];
    snprintf(zSync, sizeof zSync, "%d", dirSync);
    tvfsExecTcl(p, "xDelete", zPath, zSync, (char*)0);
    tvfsResultCode(p, &rc);
  }
  if( rc==SQLITE_OK ) rc = PARENTVFS(pVfs)->xDelete(PARENTVFS(pVfs), zPath, dirSync);
  return rc;
}

static int tvfsAccess(sqlite3_vfs *pVfs, const char *zPath, int flags, int *pResOut){
  Testvfs *p = (Testvfs *)pVfs->pAppData;
  if( p->hasScript && p->mask&TESTVFS_ACCESS_MASK ){
    int rc;
    const char *zArg = "";
    if( flags==SQLITE_ACCESS_EXISTS ) zArg = "SQLITE_ACCESS_EXISTS";
    if( flags==SQLITE_ACCESS_READWRITE ) zArg = "SQLITE_ACCESS_READWRITE";
    if( flags==SQLITE_ACCESS_READ ) zArg = "SQLITE_ACCESS_READ";
    tvfsExecTcl(p, "xAccess", zPath, zArg, (char*)0);
    if( tvfsResultCode(p, &rc) ){
      if( rc!=SQLITE_OK ) return rc;
    }else{
      /* Tcl_GetBooleanFromObj */
      const char *z = p->zResult;
      static const char *azTrue[] = {"1","true","yes","on",0};
      static const char *azFalse[] = {"0","false","no","off",0};
      for(int i=0; azTrue[i]; i++){
        if( sqlite3_stricmp(z, azTrue[i])==0 ){ *pResOut = 1; return SQLITE_OK; }
      }
      for(int i=0; azFalse[i]; i++){
        if( sqlite3_stricmp(z, azFalse[i])==0 ){ *pResOut = 0; return SQLITE_OK; }
      }
      if( z[0] && strspn(z, "0123456789")==strlen(z) ){ *pResOut = atoi(z)!=0; return SQLITE_OK; }
    }
  }
  return PARENTVFS(pVfs)->xAccess(PARENTVFS(pVfs), zPath, flags, pResOut);
}

static int tvfsFullPathname(sqlite3_vfs *pVfs, const char *zPath, int nOut, char *zOut){
  Testvfs *p = (Testvfs *)pVfs->pAppData;
  if( p->hasScript && p->mask&TESTVFS_FULLPATHNAME_MASK ){
    int rc;
    tvfsExecTcl(p, "xFullPathname", zPath, (char*)0);
    if( tvfsResultCode(p, &rc) ){
      if( rc!=SQLITE_OK ) return rc;
    }
  }
  return PARENTVFS(pVfs)->xFullPathname(PARENTVFS(pVfs), zPath, nOut, zOut);
}

static void *tvfsDlOpen(sqlite3_vfs *pVfs, const char *zPath){
  return PARENTVFS(pVfs)->xDlOpen(PARENTVFS(pVfs), zPath);
}
static void tvfsDlError(sqlite3_vfs *pVfs, int nByte, char *zErrMsg){
  PARENTVFS(pVfs)->xDlError(PARENTVFS(pVfs), nByte, zErrMsg);
}
static void (*tvfsDlSym(sqlite3_vfs *pVfs, void *p, const char *zSym))(void){
  return PARENTVFS(pVfs)->xDlSym(PARENTVFS(pVfs), p, zSym);
}
static void tvfsDlClose(sqlite3_vfs *pVfs, void *pHandle){
  PARENTVFS(pVfs)->xDlClose(PARENTVFS(pVfs), pHandle);
}
static int tvfsRandomness(sqlite3_vfs *pVfs, int nByte, char *zBufOut){
  return PARENTVFS(pVfs)->xRandomness(PARENTVFS(pVfs), nByte, zBufOut);
}
static int tvfsSleep(sqlite3_vfs *pVfs, int nMicro){
  Testvfs *p = (Testvfs *)pVfs->pAppData;
  if( p->hasScript && (p->mask&TESTVFS_SLEEP_MASK) ){
    char z[32];
    snprintf(z, sizeof z, "%d", nMicro);
    tvfsExecTcl(p, "xSleep", z, (char*)0);
  }
  return PARENTVFS(pVfs)->xSleep(PARENTVFS(pVfs), nMicro);
}
static int tvfsCurrentTime(sqlite3_vfs *pVfs, double *pTimeOut){
  return PARENTVFS(pVfs)->xCurrentTime(PARENTVFS(pVfs), pTimeOut);
}

static Testvfs *tvfsFind(const char *zName){
  for(Testvfs *p=pAllTvfs; p; p=p->pNextVfs){
    if( !strcmp(p->zName, zName) ) return p;
  }
  return 0;
}

static void tvfsFree(Testvfs *p){
  Testvfs **pp;
  for(pp=&pAllTvfs; *pp!=p; pp=&(*pp)->pNextVfs);
  *pp = p->pNextVfs;
  sqlite3_vfs_unregister(p->pVfs);
  /* (The sqlite3_vfs and the Testvfs stay allocated: files opened through
  ** it may still be open, as in testfixture where this would be freed.) */
}

/* The requests:
**   tvfs_new NAME NOSHM FULLSHM DEFAULT IVERSION MXPATHNAME SZOSFILE
**   tvfs NAME script HAS | filter MASK | ioerr|fullerr|cantopenerr ?CNT PERSIST?
**   tvfs NAME delete | devchar ?VALUE? | sectorsize ?VALUE? | shm FILE ?DATA?
** Each answers "ok VALUE" or "err 1 MESSAGE". */
static void tvfsRequest(Frame *f, Frame *o){
  const char *c = f->z[0];
  if( !strcmp(c,"tvfs_new") ){
    static const sqlite3_vfs tvfs_vfs = {
      3, 0, 0, 0, 0, 0, tvfsOpen, tvfsDelete, tvfsAccess, tvfsFullPathname,
      tvfsDlOpen, tvfsDlError, tvfsDlSym, tvfsDlClose, tvfsRandomness,
      tvfsSleep, tvfsCurrentTime, 0, 0, 0, 0, 0
    };
    Testvfs *pOld = tvfsFind(f->z[1]);
    if( pOld ) tvfsFree(pOld);
    Testvfs *p = (Testvfs *)calloc(1, sizeof(Testvfs));
    p->iDevchar = -1;
    p->iSectorsize = -1;
    p->zName = strdup(f->z[1]);
    p->pParent = sqlite3_vfs_find(0);
    sqlite3_vfs *pVfs = (sqlite3_vfs *)malloc(sizeof(sqlite3_vfs));
    memcpy(pVfs, &tvfs_vfs, sizeof(sqlite3_vfs));
    pVfs->pAppData = p;
    pVfs->iVersion = atoi(f->z[5]);
    pVfs->zName = p->zName;
    pVfs->mxPathname = p->pParent->mxPathname;
    int mx = atoi(f->z[6]);
    if( mx>=0 && mx<pVfs->mxPathname ) pVfs->mxPathname = mx;
    int sz = atoi(f->z[7]);
    pVfs->szOsFile = sz < (int)sizeof(TestvfsFile) ? (int)sizeof(TestvfsFile) : sz;
    p->pVfs = pVfs;
    p->isNoshm = atoi(f->z[2]);
    p->isFullshm = atoi(f->z[3]);
    p->mask = TESTVFS_ALL_MASK;
    p->pNextVfs = pAllTvfs;
    pAllTvfs = p;
    sqlite3_vfs_register(pVfs, atoi(f->z[4]));
    fr_str(o,"ok"); fr_str(o,"");
    return;
  }
  Testvfs *p = tvfsFind(f->z[1]);
  const char *zSub = f->n>2 ? f->z[2] : "";
  if( !p ){ fr_str(o,"err"); fr_int(o,1); fr_str(o,"no such testvfs"); return; }
  if( !strcmp(zSub,"script") ){
    p->hasScript = atoi(f->z[3]);
    fr_str(o,"ok"); fr_str(o,"");
  }else if( !strcmp(zSub,"filter") ){
    p->mask = atoi(f->z[3]);
    fr_str(o,"ok"); fr_str(o,"");
  }else if( !strcmp(zSub,"ioerr") || !strcmp(zSub,"fullerr") || !strcmp(zSub,"cantopenerr") ){
    TestFaultInject *pTest = zSub[0]=='i' ? &p->ioerr_err : zSub[0]=='f' ? &p->full_err : &p->cantopen_err;
    int iRet = pTest->nFail;
    pTest->nFail = 0;
    pTest->eFault = 0;
    pTest->iCnt = 0;
    if( f->n>4 ){
      pTest->eFault = atoi(f->z[4]) ? FAULT_INJECT_PERSISTENT : FAULT_INJECT_TRANSIENT;
      pTest->iCnt = atoi(f->z[3]);
    }
    fr_str(o,"ok"); fr_int(o,iRet);
  }else if( !strcmp(zSub,"delete") ){
    tvfsFree(p);
    fr_str(o,"ok"); fr_str(o,"");
  }else if( !strcmp(zSub,"devchar") ){
    if( f->n>3 ) p->iDevchar = atoi(f->z[3]);
    fr_str(o,"ok"); fr_int(o,p->iDevchar);
  }else if( !strcmp(zSub,"sectorsize") ){
    if( f->n>3 ) p->iSectorsize = atoi(f->z[3]);
    fr_str(o,"ok"); fr_int(o,p->iSectorsize);
  }else if( !strcmp(zSub,"shm") ){
    char *zName = (char*)malloc(p->pParent->mxPathname+1);
    int rc = p->pParent->xFullPathname(p->pParent, f->z[3], p->pParent->mxPathname, zName);
    TestvfsBuffer *pBuffer = 0;
    if( rc==SQLITE_OK ){
      for(pBuffer=p->pBuffer; pBuffer; pBuffer=pBuffer->pNext){
        if( 0==strcmp(pBuffer->zFile, zName) ) break;
      }
    }
    free(zName);
    if( rc!=SQLITE_OK ){
      fr_str(o,"err"); fr_int(o,1);
      char *m = sqlite3_mprintf("failed to get full path: %s", f->z[3]); fr_str(o,m); sqlite3_free(m);
      return;
    }
    if( !pBuffer ){
      fr_str(o,"err"); fr_int(o,1);
      char *m = sqlite3_mprintf("no such file: %s", f->z[3]); fr_str(o,m); sqlite3_free(m);
      return;
    }
    if( f->n>4 ){
      int n = f->len[4];
      const unsigned char *a = (const unsigned char*)f->z[4];
      int pgsz = pBuffer->pgsz ? pBuffer->pgsz : 65536;
      for(int i=0; i*pgsz<n; i++){
        int nByte = pgsz;
        tvfsAllocPage(pBuffer, i, pgsz);
        if( n-i*pgsz<pgsz ) nByte = n-i*pgsz;  /* (C copies n: a bug) */
        memcpy(pBuffer->aPage[i], &a[i*pgsz], nByte);
      }
    }
    int pgsz = pBuffer->pgsz ? pBuffer->pgsz : 65536;
    int nPage = 0;
    while( nPage<TESTVFS_MAX_PAGES && pBuffer->aPage[nPage] ) nPage++;
    char *zOut = (char*)malloc((size_t)nPage*pgsz + 1);
    for(int i=0; i<nPage; i++) memcpy(zOut + (size_t)i*pgsz, pBuffer->aPage[i], pgsz);
    fr_str(o,"ok"); fr_add(o, zOut, nPage*pgsz);
    free(zOut);
  }else{
    fr_str(o,"err"); fr_int(o,1); fr_str(o,"unknown testvfs subcommand");
  }
}
