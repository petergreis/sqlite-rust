/* The crash VFS (test6.c of SQLite, public domain): writes are kept in a
** list until a sync, and the iCrash'th sync of the crash file writes out
** some of them, drops some and trashes the sectors of others at random,
** then "exits".
**
** A child "testfixture" (crashsql) is an interpreter in this process (see
** ::harness_crash_exec), so the exit is simulated: the crash marks the
** crash VFS dead, and until the child is reaped (the "crashchild" request)
** its writes, truncates, syncs and deletes change nothing on disk, nor does
** the closing of the child's connections (whose -shm files stay, as a dead
** process would leave them).  The child starts with a crash VFS state of
** its own, and the parent's comes back when it is reaped. */

typedef struct CrashFile CrashFile;
typedef struct CrashGlobal CrashGlobal;
typedef struct WriteBuffer WriteBuffer;

struct WriteBuffer {
  sqlite3_int64 iOffset;
  int nBuf;
  unsigned char *zBuf;
  CrashFile *pFile;
  WriteBuffer *pNext;
};

struct CrashFile {
  const sqlite3_io_methods *pMethod;
  sqlite3_file *pRealFile;
  char *zName;
  int flags;
  unsigned char *zData;
  int nData;
  sqlite3_int64 iSize;
};

struct CrashGlobal {
  WriteBuffer *pWriteList;
  WriteBuffer *pWriteListEnd;
  int iSectorSize;
  int iDeviceCharacteristics;
  int iCrash;
  char zCrashFile[500];
};

static CrashGlobal gCrash = {0, 0, 4096, 0, 0, {0}};
/* The simulated exit happened: nothing more reaches the disk. */
static int crashDead = 0;
/* It came by a crash: until the child is reaped, the reply to its requests
** is "dead" (and the harness stops it). */
static int crashStop = 0;
/* A child runs: the parent's state, and whether the crash VFS was
** registered for it (and as the default). */
static CrashGlobal gCrashParent;
static int crashParentReg = 0, crashParentDflt = 0;

static void crashFreeList(void){
  WriteBuffer *p = gCrash.pWriteList;
  while( p ){ WriteBuffer *n = p->pNext; free(p); p = n; }
  gCrash.pWriteList = gCrash.pWriteListEnd = 0;
}

static int crashWriteDbFile(CrashFile *p, unsigned char *z, sqlite3_int64 iAmt, sqlite3_int64 iOff){
  int rc = SQLITE_OK;
  if( iAmt>0 ){
    rc = p->pRealFile->pMethods->xWrite(p->pRealFile, z, (int)iAmt, iOff);
  }
  return rc;
}

static int writeListSync(CrashFile *pFile, int isCrash){
  int rc = SQLITE_OK;
  int iDc = gCrash.iDeviceCharacteristics;
  WriteBuffer *pWrite;
  WriteBuffer **ppPtr;
  WriteBuffer *pFinal = 0;
  if( crashDead ) return SQLITE_OK;
  if( !isCrash ){
    for(pWrite=gCrash.pWriteList; pWrite; pWrite=pWrite->pNext){
      if( pWrite->pFile==pFile ){
        pFinal = pWrite;
      }
    }
  }else if( iDc&(SQLITE_IOCAP_SEQUENTIAL|SQLITE_IOCAP_SAFE_APPEND) ){
    int nWrite = 0;
    int iFinal;
    for(pWrite=gCrash.pWriteList; pWrite; pWrite=pWrite->pNext) nWrite++;
    sqlite3_randomness(sizeof(int), &iFinal);
    /* (Upstream: an empty list divides by zero.) */
    iFinal = nWrite ? ((iFinal<0)?-1*iFinal:iFinal)%nWrite : 0;
    for(pWrite=gCrash.pWriteList; iFinal>0; pWrite=pWrite->pNext) iFinal--;
    pFinal = pWrite;
  }

  ppPtr = &gCrash.pWriteList;
  for(pWrite=*ppPtr; rc==SQLITE_OK && pWrite; pWrite=*ppPtr){
    sqlite3_file *pRealFile = pWrite->pFile->pRealFile;
    int eAction = 0;
    if( !isCrash ){
      eAction = 2;
      if( (pWrite->pFile==pFile || iDc&SQLITE_IOCAP_SEQUENTIAL) ){
        eAction = 1;
      }
    }else{
      char random;
      sqlite3_randomness(1, &random);
      if( (iDc&SQLITE_IOCAP_ATOMIC) || (pWrite->zBuf==0) ){
        random &= 0x01;
      }
      if( (iDc&SQLITE_IOCAP_SEQUENTIAL && pWrite!=pFinal) ){
        random = 0;
      }
      if( iDc&SQLITE_IOCAP_SAFE_APPEND && pWrite->zBuf ){
        sqlite3_int64 iSize;
        pRealFile->pMethods->xFileSize(pRealFile, &iSize);
        if( iSize==pWrite->iOffset ){
          random = 0;
        }
      }
      if( (random&0x06)==0x06 ){
        eAction = 3;
      }else{
        eAction = ((random&0x01)?2:1);
      }
    }

    switch( eAction ){
      case 1: {
        if( pWrite->zBuf ){
          rc = crashWriteDbFile(pWrite->pFile, pWrite->zBuf, pWrite->nBuf, pWrite->iOffset);
        }else{
          rc = pRealFile->pMethods->xTruncate(pRealFile, pWrite->iOffset);
        }
        *ppPtr = pWrite->pNext;
        free(pWrite);
        break;
      }
      case 2: {
        ppPtr = &pWrite->pNext;
        break;
      }
      case 3: {
        unsigned char *zGarbage;
        int iFirst = (int)(pWrite->iOffset/gCrash.iSectorSize);
        int iLast = (int)((pWrite->iOffset+pWrite->nBuf-1)/gCrash.iSectorSize);
        zGarbage = malloc(gCrash.iSectorSize);
        if( zGarbage ){
          sqlite3_int64 i;
          for(i=iFirst; rc==SQLITE_OK && i<=iLast; i++){
            sqlite3_randomness(gCrash.iSectorSize, zGarbage);
            rc = crashWriteDbFile(pWrite->pFile, zGarbage, gCrash.iSectorSize, i*gCrash.iSectorSize);
          }
          free(zGarbage);
        }else{
          rc = SQLITE_NOMEM;
        }
        ppPtr = &pWrite->pNext;
        break;
      }
    }

    if( pWrite==pFinal ) break;
  }

  if( rc==SQLITE_OK && isCrash ){
    /* exit(-1) */
    crashDead = 1;
    crashStop = 1;
    crashFreeList();
    return SQLITE_OK;
  }

  for(pWrite=gCrash.pWriteList; pWrite && pWrite->pNext; pWrite=pWrite->pNext);
  gCrash.pWriteListEnd = pWrite;
  return rc;
}

static int writeListAppend(sqlite3_file *pFile, sqlite3_int64 iOffset, const unsigned char *zBuf, int nBuf){
  WriteBuffer *pNew;
  if( crashDead ) return SQLITE_OK;
  pNew = (WriteBuffer *)malloc(sizeof(WriteBuffer) + nBuf);
  memset(pNew, 0, sizeof(WriteBuffer)+nBuf);
  pNew->iOffset = iOffset;
  pNew->nBuf = nBuf;
  pNew->pFile = (CrashFile *)pFile;
  if( zBuf ){
    pNew->zBuf = (unsigned char *)&pNew[1];
    memcpy(pNew->zBuf, zBuf, nBuf);
  }
  if( gCrash.pWriteList ){
    gCrash.pWriteListEnd->pNext = pNew;
  }else{
    gCrash.pWriteList = pNew;
  }
  gCrash.pWriteListEnd = pNew;
  return SQLITE_OK;
}

static int cfClose(sqlite3_file *pFile){
  CrashFile *pCrash = (CrashFile *)pFile;
  writeListSync(pCrash, 0);
  pCrash->pRealFile->pMethods->xClose(pCrash->pRealFile);
  free(pCrash->zData);
  return SQLITE_OK;
}

static int cfRead(sqlite3_file *pFile, void *zBuf, int iAmt, sqlite3_int64 iOfst){
  CrashFile *pCrash = (CrashFile *)pFile;
  int nCopy = (int)(iAmt < (pCrash->iSize - iOfst) ? (sqlite3_int64)iAmt : (pCrash->iSize - iOfst));
  if( nCopy>0 ){
    memcpy(zBuf, &pCrash->zData[iOfst], nCopy);
  }
  if( nCopy<iAmt ){
    return SQLITE_IOERR_SHORT_READ;
  }
  return SQLITE_OK;
}

static int cfWrite(sqlite3_file *pFile, const void *zBuf, int iAmt, sqlite3_int64 iOfst){
  CrashFile *pCrash = (CrashFile *)pFile;
  if( iAmt+iOfst>pCrash->iSize ){
    pCrash->iSize = (int)(iAmt+iOfst);
  }
  while( pCrash->iSize>pCrash->nData ){
    unsigned char *zNew;
    int nNew = (pCrash->nData*2) + 4096;
    zNew = realloc(pCrash->zData, nNew);
    if( !zNew ){
      return SQLITE_NOMEM;
    }
    memset(&zNew[pCrash->nData], 0, nNew-pCrash->nData);
    pCrash->nData = nNew;
    pCrash->zData = zNew;
  }
  memcpy(&pCrash->zData[iOfst], zBuf, iAmt);
  return writeListAppend(pFile, iOfst, zBuf, iAmt);
}

static int cfTruncate(sqlite3_file *pFile, sqlite3_int64 size){
  CrashFile *pCrash = (CrashFile *)pFile;
  if( pCrash->iSize>size ){
    pCrash->iSize = (int)size;
  }
  return writeListAppend(pFile, size, 0, 0);
}

static int cfSync(sqlite3_file *pFile, int flags){
  CrashFile *pCrash = (CrashFile *)pFile;
  int isCrash = 0;
  const char *zName = pCrash->zName;
  const char *zCrashFile = gCrash.zCrashFile;
  int nName = (int)strlen(zName);
  int nCrashFile = (int)strlen(zCrashFile);
  (void)flags;
  if( crashDead ) return SQLITE_OK;
  if( nCrashFile>0 && zCrashFile[nCrashFile-1]=='*' ){
    nCrashFile--;
    if( nName>nCrashFile ) nName = nCrashFile;
  }
  if( nName==nCrashFile && 0==memcmp(zName, zCrashFile, nName) ){
    if( (--gCrash.iCrash)==0 ) isCrash = 1;
  }
  return writeListSync(pCrash, isCrash);
}

static int cfFileSize(sqlite3_file *pFile, sqlite3_int64 *pSize){
  *pSize = ((CrashFile *)pFile)->iSize;
  return SQLITE_OK;
}

static int cfLock(sqlite3_file *pFile, int eLock){
  sqlite3_file *p = ((CrashFile *)pFile)->pRealFile;
  return p->pMethods->xLock(p, eLock);
}
static int cfUnlock(sqlite3_file *pFile, int eLock){
  sqlite3_file *p = ((CrashFile *)pFile)->pRealFile;
  return p->pMethods->xUnlock(p, eLock);
}
static int cfCheckReservedLock(sqlite3_file *pFile, int *pResOut){
  sqlite3_file *p = ((CrashFile *)pFile)->pRealFile;
  return p->pMethods->xCheckReservedLock(p, pResOut);
}
static int cfFileControl(sqlite3_file *pFile, int op, void *pArg){
  sqlite3_file *p = ((CrashFile *)pFile)->pRealFile;
  if( op==SQLITE_FCNTL_SIZE_HINT ){
    CrashFile *pCrash = (CrashFile *)pFile;
    sqlite3_int64 nByte = *(sqlite3_int64 *)pArg;
    if( nByte>pCrash->iSize ){
      if( SQLITE_OK==writeListAppend(pFile, nByte, 0, 0) ){
        pCrash->iSize = (int)nByte;
      }
    }
    return SQLITE_OK;
  }
  return p->pMethods->xFileControl(p, op, pArg);
}
static int cfSectorSize(sqlite3_file *pFile){ (void)pFile; return gCrash.iSectorSize; }
static int cfDeviceCharacteristics(sqlite3_file *pFile){ (void)pFile; return gCrash.iDeviceCharacteristics; }
static int cfShmLock(sqlite3_file *pFile, int ofst, int n, int flags){
  sqlite3_file *pReal = ((CrashFile*)pFile)->pRealFile;
  return pReal->pMethods->xShmLock(pReal, ofst, n, flags);
}
static void cfShmBarrier(sqlite3_file *pFile){
  sqlite3_file *pReal = ((CrashFile*)pFile)->pRealFile;
  pReal->pMethods->xShmBarrier(pReal);
}
static int cfShmUnmap(sqlite3_file *pFile, int delFlag){
  sqlite3_file *pReal = ((CrashFile*)pFile)->pRealFile;
  /* (A dead process deletes nothing.) */
  return pReal->pMethods->xShmUnmap(pReal, crashDead ? 0 : delFlag);
}
static int cfShmMap(sqlite3_file *pFile, int iRegion, int sz, int w, void volatile **pp){
  sqlite3_file *pReal = ((CrashFile*)pFile)->pRealFile;
  return pReal->pMethods->xShmMap(pReal, iRegion, sz, w, pp);
}

static const sqlite3_io_methods CrashFileVtab = {
  2, cfClose, cfRead, cfWrite, cfTruncate, cfSync, cfFileSize, cfLock,
  cfUnlock, cfCheckReservedLock, cfFileControl, cfSectorSize,
  cfDeviceCharacteristics, cfShmMap, cfShmLock, cfShmBarrier, cfShmUnmap
};

static int cfOpen(sqlite3_vfs *pCfVfs, const char *zName, sqlite3_file *pFile, int flags, int *pOutFlags){
  sqlite3_vfs *pVfs = (sqlite3_vfs *)pCfVfs->pAppData;
  int rc;
  CrashFile *pWrapper = (CrashFile *)pFile;
  sqlite3_file *pReal = (sqlite3_file*)&pWrapper[1];

  memset(pWrapper, 0, sizeof(CrashFile));
  rc = pVfs->xOpen(pVfs, zName, pReal, flags, pOutFlags);

  if( rc==SQLITE_OK ){
    sqlite3_int64 iSize;
    pWrapper->pMethod = &CrashFileVtab;
    pWrapper->zName = (char *)zName;
    pWrapper->pRealFile = pReal;
    rc = pReal->pMethods->xFileSize(pReal, &iSize);
    pWrapper->iSize = (int)iSize;
    pWrapper->flags = flags;
  }
  if( rc==SQLITE_OK ){
    pWrapper->nData = (int)(4096 + pWrapper->iSize);
    pWrapper->zData = malloc(pWrapper->nData);
    if( pWrapper->zData ){
      sqlite3_int64 iOff;
      memset(pWrapper->zData, 0, pWrapper->nData);
      for(iOff=0; iOff<pWrapper->iSize; iOff += 512){
        int nRead = (int)(pWrapper->iSize - iOff);
        if( nRead>512 ) nRead = 512;
        rc = pReal->pMethods->xRead(pReal, &pWrapper->zData[iOff], nRead, iOff);
      }
    }else{
      rc = SQLITE_NOMEM;
    }
  }
  if( rc!=SQLITE_OK && pWrapper->pMethod ){
    pFile->pMethods->xClose(pFile);
  }
  return rc;
}

static int cfDelete(sqlite3_vfs *pCfVfs, const char *zPath, int dirSync){
  sqlite3_vfs *pVfs = (sqlite3_vfs *)pCfVfs->pAppData;
  if( crashDead ) return SQLITE_OK;
  return pVfs->xDelete(pVfs, zPath, dirSync);
}
static int cfAccess(sqlite3_vfs *pCfVfs, const char *zPath, int flags, int *pResOut){
  sqlite3_vfs *pVfs = (sqlite3_vfs *)pCfVfs->pAppData;
  return pVfs->xAccess(pVfs, zPath, flags, pResOut);
}
static int cfFullPathname(sqlite3_vfs *pCfVfs, const char *zPath, int nPathOut, char *zPathOut){
  sqlite3_vfs *pVfs = (sqlite3_vfs *)pCfVfs->pAppData;
  return pVfs->xFullPathname(pVfs, zPath, nPathOut, zPathOut);
}
static void *cfDlOpen(sqlite3_vfs *pCfVfs, const char *zPath){
  sqlite3_vfs *pVfs = (sqlite3_vfs *)pCfVfs->pAppData;
  return pVfs->xDlOpen(pVfs, zPath);
}
static void cfDlError(sqlite3_vfs *pCfVfs, int nByte, char *zErrMsg){
  sqlite3_vfs *pVfs = (sqlite3_vfs *)pCfVfs->pAppData;
  pVfs->xDlError(pVfs, nByte, zErrMsg);
}
static void (*cfDlSym(sqlite3_vfs *pCfVfs, void *pH, const char *zSym))(void){
  sqlite3_vfs *pVfs = (sqlite3_vfs *)pCfVfs->pAppData;
  return pVfs->xDlSym(pVfs, pH, zSym);
}
static void cfDlClose(sqlite3_vfs *pCfVfs, void *pHandle){
  sqlite3_vfs *pVfs = (sqlite3_vfs *)pCfVfs->pAppData;
  pVfs->xDlClose(pVfs, pHandle);
}
static int cfRandomness(sqlite3_vfs *pCfVfs, int nByte, char *zBufOut){
  sqlite3_vfs *pVfs = (sqlite3_vfs *)pCfVfs->pAppData;
  return pVfs->xRandomness(pVfs, nByte, zBufOut);
}
static int cfSleep(sqlite3_vfs *pCfVfs, int nMicro){
  sqlite3_vfs *pVfs = (sqlite3_vfs *)pCfVfs->pAppData;
  return pVfs->xSleep(pVfs, nMicro);
}
static int cfCurrentTime(sqlite3_vfs *pCfVfs, double *pTimeOut){
  sqlite3_vfs *pVfs = (sqlite3_vfs *)pCfVfs->pAppData;
  return pVfs->xCurrentTime(pVfs, pTimeOut);
}
static int cfGetLastError(sqlite3_vfs *pCfVfs, int n, char *z){
  sqlite3_vfs *pVfs = (sqlite3_vfs *)pCfVfs->pAppData;
  return pVfs->xGetLastError(pVfs, n, z);
}

static sqlite3_vfs crashVfs = {
  2, 0, 0, 0, "crash", 0,
  cfOpen, cfDelete, cfAccess, cfFullPathname, cfDlOpen, cfDlError, cfDlSym,
  cfDlClose, cfRandomness, cfSleep, cfCurrentTime, cfGetLastError, 0
};

/* crashEnableCmd */
static void crashEnable(int isEnable, int isDefault){
  if( (isEnable && crashVfs.pAppData) || (!isEnable && !crashVfs.pAppData) ){
    return;
  }
  if( crashVfs.pAppData==0 ){
    sqlite3_vfs *pOriginalVfs = sqlite3_vfs_find(0);
    crashVfs.mxPathname = pOriginalVfs->mxPathname;
    crashVfs.pAppData = (void *)pOriginalVfs;
    crashVfs.szOsFile = sizeof(CrashFile) + pOriginalVfs->szOsFile;
    sqlite3_vfs_register(&crashVfs, isDefault);
  }else{
    crashVfs.pAppData = 0;
    sqlite3_vfs_unregister(&crashVfs);
  }
}

/* The crash requests; 1 if c is one. */
static int crashRequest(const char *c, Frame *f, Frame *o){
  if(!strcmp(c,"crashenable")){        /* ENABLE DEFAULT */
    crashEnable(atoi(f->z[1]), atoi(f->z[2]));
    fr_str(o,"ok");
  }else if(!strcmp(c,"crashparams")){  /* DC SS DELAY FILE (-1: unchanged) */
    int iDc = atoi(f->z[1]), iSs = atoi(f->z[2]);
    if( f->len[4]>=(int)sizeof(gCrash.zCrashFile) ){
      fr_str(o,"ok"); fr_int(o,1);
    }else{
      if( iDc>=0 ) gCrash.iDeviceCharacteristics = iDc;
      if( iSs>=0 ) gCrash.iSectorSize = iSs;
      gCrash.iCrash = atoi(f->z[3]);
      memcpy(gCrash.zCrashFile, f->z[4], f->len[4]+1);
      fr_str(o,"ok"); fr_int(o,0);
    }
  }else if(!strcmp(c,"crashabort")){   /* sqlite_abort: abort() */
    crashDead = 2;
    crashStop = 1;
    fr_str(o,"ok");
  }else if(!strcmp(c,"crashnow")){     /* sqlite3_crash_now */
    writeListSync(0, 1);
    fr_str(o,"ok");
  }else if(!strcmp(c,"crashchild")){
    /* 1: a child starts.  0: it exits (the reply: whether it crashed).
    ** 2: it is gone (its connections closed). */
    int op = atoi(f->z[1]);
    fr_str(o,"ok");
    if( op==1 ){
      gCrashParent = gCrash;
      memset(&gCrash, 0, sizeof(gCrash));
      gCrash.iSectorSize = 4096;
      crashParentReg = crashVfs.pAppData!=0;
      crashParentDflt = crashParentReg && sqlite3_vfs_find(0)==&crashVfs;
      if( crashParentReg ){ sqlite3_vfs_unregister(&crashVfs); crashVfs.pAppData = 0; }
      crashDead = 0;
      crashStop = 0;
    }else if( op==0 ){
      fr_int(o, crashDead);
      crashDead = 1;
      crashStop = 0;
    }else{
      crashFreeList();
      crashDead = 0;
      crashStop = 0;
      if( crashVfs.pAppData ){ sqlite3_vfs_unregister(&crashVfs); crashVfs.pAppData = 0; }
      gCrash = gCrashParent;
      if( crashParentReg ) crashEnable(1, crashParentDflt);
    }
  }else{
    return 0;
  }
  return 1;
}
