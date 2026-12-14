/* The "devsym" VFS of testfixture (src/test_devsym.c, set up by
** sqlite3_simulate_device of src/test6.c): the default VFS of the moment
** it is first asked for, with the sector size and device characteristics
** the test chooses.  Written over the public API (test_devsym.c needs the
** library's internals); included by server.c.  The port's twin is
** crates/tcltest/src/devsym.rs.
**
**   devsym DC SECTORSIZE   (-1: 0 and 512)
*/
typedef struct devsym_file devsym_file;
struct devsym_file {
  sqlite3_file base;
  sqlite3_file *pReal;
};

static struct {
  sqlite3_vfs *pVfs;
  int iDeviceChar;
  int iSectorSize;
} gDevsym = {0, 0, 512};

static int devsymClose(sqlite3_file *pFile){
  devsym_file *p = (devsym_file *)pFile;
  int rc = p->pReal->pMethods ? p->pReal->pMethods->xClose(p->pReal) : 0;
  p->pReal->pMethods = 0;
  return rc;
}
#define REAL(p) (((devsym_file*)(p))->pReal)
static int devsymRead(sqlite3_file *f, void *z, int n, sqlite3_int64 o){
  return REAL(f)->pMethods->xRead(REAL(f), z, n, o);
}
static int devsymWrite(sqlite3_file *f, const void *z, int n, sqlite3_int64 o){
  return REAL(f)->pMethods->xWrite(REAL(f), z, n, o);
}
static int devsymTruncate(sqlite3_file *f, sqlite3_int64 n){
  return REAL(f)->pMethods->xTruncate(REAL(f), n);
}
static int devsymSync(sqlite3_file *f, int flags){
  return REAL(f)->pMethods->xSync(REAL(f), flags);
}
static int devsymFileSize(sqlite3_file *f, sqlite3_int64 *p){
  return REAL(f)->pMethods->xFileSize(REAL(f), p);
}
static int devsymLock(sqlite3_file *f, int e){
  return REAL(f)->pMethods->xLock(REAL(f), e);
}
static int devsymUnlock(sqlite3_file *f, int e){
  return REAL(f)->pMethods->xUnlock(REAL(f), e);
}
static int devsymCheckReservedLock(sqlite3_file *f, int *p){
  return REAL(f)->pMethods->xCheckReservedLock(REAL(f), p);
}
static int devsymFileControl(sqlite3_file *f, int op, void *pArg){
  return REAL(f)->pMethods->xFileControl(REAL(f), op, pArg);
}
static int devsymSectorSize(sqlite3_file *f){
  (void)f; return gDevsym.iSectorSize;
}
static int devsymDeviceCharacteristics(sqlite3_file *f){
  (void)f; return gDevsym.iDeviceChar;
}
static int devsymShmLock(sqlite3_file *f, int ofst, int n, int flags){
  return REAL(f)->pMethods->xShmLock(REAL(f), ofst, n, flags);
}
static int devsymShmMap(sqlite3_file *f, int i, int sz, int w, void volatile **pp){
  return REAL(f)->pMethods->xShmMap(REAL(f), i, sz, w, pp);
}
static void devsymShmBarrier(sqlite3_file *f){
  REAL(f)->pMethods->xShmBarrier(REAL(f));
}
static int devsymShmUnmap(sqlite3_file *f, int d){
  return REAL(f)->pMethods->xShmUnmap(REAL(f), d);
}
static sqlite3_io_methods devsym_io_methods = {
  2, devsymClose, devsymRead, devsymWrite, devsymTruncate, devsymSync,
  devsymFileSize, devsymLock, devsymUnlock, devsymCheckReservedLock,
  devsymFileControl, devsymSectorSize, devsymDeviceCharacteristics,
  devsymShmMap, devsymShmLock, devsymShmBarrier, devsymShmUnmap
};

static int devsymOpen(sqlite3_vfs *pVfs, const char *zName, sqlite3_file *pFile,
                      int flags, int *pOutFlags){
  devsym_file *p = (devsym_file *)pFile;
  int rc;
  (void)pVfs;
  p->pReal = (sqlite3_file *)&p[1];
  rc = gDevsym.pVfs->xOpen(gDevsym.pVfs, zName, p->pReal, flags, pOutFlags);
  pFile->pMethods = p->pReal->pMethods ? &devsym_io_methods : 0;
  return rc;
}
static int devsymDelete(sqlite3_vfs *v, const char *z, int d){
  (void)v; return gDevsym.pVfs->xDelete(gDevsym.pVfs, z, d);
}
static int devsymAccess(sqlite3_vfs *v, const char *z, int f, int *p){
  (void)v; return gDevsym.pVfs->xAccess(gDevsym.pVfs, z, f, p);
}
static int devsymFullPathname(sqlite3_vfs *v, const char *z, int n, char *zOut){
  (void)v; return gDevsym.pVfs->xFullPathname(gDevsym.pVfs, z, n, zOut);
}
static int devsymRandomness(sqlite3_vfs *v, int n, char *z){
  (void)v; return gDevsym.pVfs->xRandomness(gDevsym.pVfs, n, z);
}
static int devsymSleep(sqlite3_vfs *v, int n){
  (void)v; return gDevsym.pVfs->xSleep(gDevsym.pVfs, n);
}
static int devsymCurrentTime(sqlite3_vfs *v, double *p){
  (void)v; return gDevsym.pVfs->xCurrentTime(gDevsym.pVfs, p);
}

static sqlite3_vfs devsym_vfs = {
  2, sizeof(devsym_file), 512, 0, "devsym", 0,
  devsymOpen, devsymDelete, devsymAccess, devsymFullPathname,
  0, 0, 0, 0,                 /* no extension loading */
  devsymRandomness, devsymSleep, devsymCurrentTime, 0, 0
};

static sqlite3_vfs writecrash_vfs;
static void devsymRegister(int iDc, int iSectorSize){
  if( gDevsym.pVfs==0 ){
    gDevsym.pVfs = sqlite3_vfs_find(0);
    devsym_vfs.szOsFile += gDevsym.pVfs->szOsFile;
    writecrash_vfs.szOsFile += gDevsym.pVfs->szOsFile;
    sqlite3_vfs_register(&devsym_vfs, 0);
    sqlite3_vfs_register(&writecrash_vfs, 0);
  }
  gDevsym.iDeviceChar = iDc>=0 ? iDc : 0;
  gDevsym.iSectorSize = iSectorSize>=0 ? iSectorSize : 512;
}

/* The "writecrash" VFS (test_devsym.c): the N'th write
** (sqlite3_crash_on_write N) aborts the process.  In a child testfixture
** (see crash.c) the abort is simulated: nothing more reaches the disk until
** the child is reaped.
**
**   crashonwrite N
*/
static int crashDead;   /* (crash.c) */
static int crashStop;
static int nWriteCrash = 0;
static int writecrashWrite(sqlite3_file *f, const void *z, int n, sqlite3_int64 o){
  if( crashDead ) return SQLITE_OK;
  if( nWriteCrash>0 ){
    nWriteCrash--;
    if( nWriteCrash==0 ){
      /* abort() */
      crashDead = 2;
      crashStop = 1;
      return SQLITE_OK;
    }
  }
  return REAL(f)->pMethods->xWrite(REAL(f), z, n, o);
}
static int writecrashTruncate(sqlite3_file *f, sqlite3_int64 n){
  if( crashDead ) return SQLITE_OK;
  return REAL(f)->pMethods->xTruncate(REAL(f), n);
}
static int writecrashSync(sqlite3_file *f, int flags){
  if( crashDead ) return SQLITE_OK;
  return REAL(f)->pMethods->xSync(REAL(f), flags);
}
static int writecrashSectorSize(sqlite3_file *f){
  return REAL(f)->pMethods->xSectorSize(REAL(f));
}
static int writecrashDeviceCharacteristics(sqlite3_file *f){
  return REAL(f)->pMethods->xDeviceCharacteristics(REAL(f));
}
static int writecrashShmUnmap(sqlite3_file *f, int d){
  return REAL(f)->pMethods->xShmUnmap(REAL(f), crashDead ? 0 : d);
}
static sqlite3_io_methods writecrash_io_methods = {
  2, devsymClose, devsymRead, writecrashWrite, writecrashTruncate,
  writecrashSync, devsymFileSize, devsymLock, devsymUnlock,
  devsymCheckReservedLock, devsymFileControl, writecrashSectorSize,
  writecrashDeviceCharacteristics, devsymShmMap, devsymShmLock,
  devsymShmBarrier, writecrashShmUnmap
};
static int writecrashOpen(sqlite3_vfs *pVfs, const char *zName, sqlite3_file *pFile,
                          int flags, int *pOutFlags){
  devsym_file *p = (devsym_file *)pFile;
  int rc;
  (void)pVfs;
  p->pReal = (sqlite3_file *)&p[1];
  rc = gDevsym.pVfs->xOpen(gDevsym.pVfs, zName, p->pReal, flags, pOutFlags);
  pFile->pMethods = p->pReal->pMethods ? &writecrash_io_methods : 0;
  return rc;
}
static int writecrashDelete(sqlite3_vfs *v, const char *z, int d){
  if( crashDead ) return SQLITE_OK;
  return devsymDelete(v, z, d);
}
static sqlite3_vfs writecrash_vfs = {
  2, sizeof(devsym_file), 512, 0, "writecrash", 0,
  writecrashOpen, writecrashDelete, devsymAccess, devsymFullPathname,
  0, 0, 0, 0,
  devsymRandomness, devsymSleep, devsymCurrentTime, 0, 0
};

/* devsym_crash_on_write */
static void devsymCrashOnWrite(int nWrite){
  if( gDevsym.pVfs==0 ){
    devsymRegister(-1, -1);
  }
  nWriteCrash = nWrite;
}
