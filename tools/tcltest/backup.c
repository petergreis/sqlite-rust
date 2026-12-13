/* Online backups for the harness: sqlite3_backup (src/test_backup.c) and
** the "backup" and "restore" subcommands of tclsqlite's database command.
** Included by server.c; the port's are in crates/tcltest/src/lib.rs.
*/
static sqlite3_backup **aBackup = 0;   /* by ID, from 1; grows as needed */
static int nBackup = 1;
static int nBackupAlloc = 0;

/* "bk_init DEST DESTNAME SRC SRCNAME": "ok ID", or "err". */
static void bkInit(Frame *f, Frame *o){
  sqlite3_backup *p = sqlite3_backup_init(getdb(f,1), f->z[2], getdb(f,3), f->z[4]);
  if( p==0 ){
    fr_str(o, "err");
    return;
  }
  if( nBackup>=nBackupAlloc ){
    nBackupAlloc = nBackupAlloc ? nBackupAlloc*2 : 1024;
    aBackup = realloc(aBackup, nBackupAlloc*sizeof(aBackup[0]));
  }
  aBackup[nBackup] = p;
  fr_str(o, "ok"); fr_int(o, nBackup++);
}
/* "bk ID step N|finish|remaining|pagecount" */
static void bkCmd(Frame *f, Frame *o){
  int id = atoi(f->z[1]);
  sqlite3_backup *p = (id>0 && id<nBackup) ? aBackup[id] : 0;
  const char *z = f->z[2];
  int r = 0;
  if( p==0 ){ fr_str(o, "err"); return; }
  if( !strcmp(z, "step") ) r = sqlite3_backup_step(p, atoi(f->z[3]));
  else if( !strcmp(z, "finish") ){ r = sqlite3_backup_finish(p); aBackup[id] = 0; }
  else if( !strcmp(z, "remaining") ) r = sqlite3_backup_remaining(p);
  else r = sqlite3_backup_pagecount(p);
  fr_str(o, "ok"); fr_int(o, r);
}

/* "dbbackup DB SRCDB FILE FLAGS" (tclsqlite DB_BACKUP) */
static void dbBackup(Frame *f, Frame *o){
  sqlite3 *pDest = 0;
  sqlite3_backup *pBackup;
  int rc = sqlite3_open_v2(f->z[3], &pDest,
             SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | atoi(f->z[4]), 0);
  if( rc!=SQLITE_OK ){
    char *z = sqlite3_mprintf("cannot open target database: %s", sqlite3_errmsg(pDest));
    sqlite3_close(pDest);
    fr_str(o, "err"); fr_str(o, z); sqlite3_free(z);
    return;
  }
  pBackup = sqlite3_backup_init(pDest, "main", getdb(f,1), f->z[2]);
  if( pBackup==0 ){
    char *z = sqlite3_mprintf("backup failed: %s", sqlite3_errmsg(pDest));
    sqlite3_close(pDest);
    fr_str(o, "err"); fr_str(o, z); sqlite3_free(z);
    return;
  }
  while( (rc = sqlite3_backup_step(pBackup,100))==SQLITE_OK ){}
  sqlite3_backup_finish(pBackup);
  if( rc==SQLITE_DONE ){
    fr_str(o, "ok");
  }else{
    char *z = sqlite3_mprintf("backup failed: %s", sqlite3_errmsg(pDest));
    fr_str(o, "err"); fr_str(o, z); sqlite3_free(z);
  }
  sqlite3_close(pDest);
}

/* "dbrestore DB DESTDB FILE FLAGS" (tclsqlite DB_RESTORE) */
static void dbRestore(Frame *f, Frame *o){
  sqlite3 *db = getdb(f,1);
  sqlite3 *pSrc = 0;
  sqlite3_backup *pBackup;
  int nTimeout = 0;
  int rc = sqlite3_open_v2(f->z[3], &pSrc, SQLITE_OPEN_READONLY | atoi(f->z[4]), 0);
  if( rc!=SQLITE_OK ){
    char *z = sqlite3_mprintf("cannot open source database: %s", sqlite3_errmsg(pSrc));
    sqlite3_close(pSrc);
    fr_str(o, "err"); fr_str(o, z); sqlite3_free(z);
    return;
  }
  pBackup = sqlite3_backup_init(db, f->z[2], pSrc, "main");
  if( pBackup==0 ){
    char *z = sqlite3_mprintf("restore failed: %s", sqlite3_errmsg(db));
    sqlite3_close(pSrc);
    fr_str(o, "err"); fr_str(o, z); sqlite3_free(z);
    return;
  }
  while( (rc = sqlite3_backup_step(pBackup,100))==SQLITE_OK || rc==SQLITE_BUSY ){
    if( rc==SQLITE_BUSY ){
      if( nTimeout++ >= 3 ) break;
      sqlite3_sleep(100);
    }
  }
  sqlite3_backup_finish(pBackup);
  if( rc==SQLITE_DONE ){
    fr_str(o, "ok");
  }else if( rc==SQLITE_BUSY || rc==SQLITE_LOCKED ){
    fr_str(o, "err"); fr_str(o, "restore failed: source database busy");
  }else{
    char *z = sqlite3_mprintf("restore failed: %s", sqlite3_errmsg(db));
    fr_str(o, "err"); fr_str(o, z); sqlite3_free(z);
  }
  sqlite3_close(pSrc);
}

/* "serialize DB SCHEMA": "ok BYTES" (tclsqlite DB_SERIALIZE) */
static void dbSerialize(Frame *f, Frame *o){
  sqlite3_int64 sz = 0;
  unsigned char *pData = sqlite3_serialize(getdb(f,1), f->z[2], &sz, SQLITE_SERIALIZE_NOCOPY);
  int needFree = 0;
  if( pData==0 ){
    pData = sqlite3_serialize(getdb(f,1), f->z[2], &sz, 0);
    needFree = 1;
  }
  fr_str(o, "ok"); fr_add(o, pData ? (void*)pData : (void*)"", pData ? (int)sz : 0);
  if( needFree ) sqlite3_free(pData);
}
/* "deserialize DB SCHEMA|"" BYTES MAXSIZE READONLY": "ok RC"
** (tclsqlite DB_DESERIALIZE) */
static void dbDeserialize(Frame *f, Frame *o){
  sqlite3 *db = getdb(f,1);
  const char *zSchema = f->len[2] ? f->z[2] : 0;
  sqlite3_int64 len = f->len[3];
  sqlite3_int64 mxSize = atoll(f->z[4]);
  unsigned char *pData = sqlite3_malloc64(len);
  int flags = atoi(f->z[5])
     ? SQLITE_DESERIALIZE_FREEONCLOSE | SQLITE_DESERIALIZE_READONLY
     : SQLITE_DESERIALIZE_FREEONCLOSE | SQLITE_DESERIALIZE_RESIZEABLE;
  int xrc;
  if( len>0 ) memcpy(pData, f->z[3], len);
  xrc = sqlite3_deserialize(db, zSchema, pData, len, len, flags);
  if( mxSize>0 ){
    sqlite3_file_control(db, zSchema, SQLITE_FCNTL_SIZE_LIMIT, &mxSize);
  }
  fr_str(o, "ok"); fr_int(o, xrc);
}
