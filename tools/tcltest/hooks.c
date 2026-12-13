/* The hooks of tclsqlite's database command (busy, commit_hook,
** progress, rollback_hook, update_hook, wal_hook, trace): each calls back
** "hook DB KIND ARG..." and the script's result decides as tclsqlite's
** handlers do.  Included by server.c; the port's are in
** crates/tcltest/src/lib.rs.
*/

/* Call back; the result text (NULL if the script failed). */
static char *hookCall(int h, const char *zKind, const char *a1, const char *a2,
                      const char *a3, const char *a4){
  Frame o = {0}, r = {0};
  char *zRes = 0;
  fr_str(&o, "hook"); fr_int(&o, h); fr_str(&o, zKind);
  if( a1 ) fr_str(&o, a1);
  if( a2 ) fr_str(&o, a2);
  if( a3 ) fr_str(&o, a3);
  if( a4 ) fr_str(&o, a4);
  send(&o); fr_free(&o);
  if( serve(&r) && r.n>1 && !strcmp(r.z[0], "ret") ) zRes = strdup(r.z[1]+1);
  fr_free(&r);
  return zRes;
}
static int hookBusy(void *p, int nTries){
  char z[30];
  char *zRes;
  int rc;
  snprintf(z, sizeof z, "%d", nTries);
  zRes = hookCall((int)(intptr_t)p, "busy", z, 0, 0, 0);
  rc = (zRes==0 || atoi(zRes)) ? 0 : 1;
  free(zRes);
  return rc;
}
static int hookCommit(void *p){
  char *zRes = hookCall((int)(intptr_t)p, "commit_hook", 0, 0, 0, 0);
  int rc = (zRes==0 || atoi(zRes)) ? 1 : 0;
  free(zRes);
  return rc;
}
static int hookProgress(void *p){
  char *zRes = hookCall((int)(intptr_t)p, "progress", 0, 0, 0, 0);
  int rc = (zRes==0 || atoi(zRes)) ? 1 : 0;
  free(zRes);
  return rc;
}
static void hookRollback(void *p){
  free(hookCall((int)(intptr_t)p, "rollback_hook", 0, 0, 0, 0));
}
static void hookUpdate(void *p, int op, const char *zDb, const char *zTbl, sqlite3_int64 iRowid){
  static const char *azStr[] = {"DELETE", "INSERT", "UPDATE"};
  char z[30];
  snprintf(z, sizeof z, "%lld", iRowid);
  free(hookCall((int)(intptr_t)p, "update_hook", azStr[(op-1)/9], zDb, zTbl, z));
}
static int hookWal(void *p, sqlite3 *db, const char *zDb, int nEntry){
  char z[30];
  char *zRes;
  int ret = SQLITE_OK;
  (void)db;
  snprintf(z, sizeof z, "%d", nEntry);
  zRes = hookCall((int)(intptr_t)p, "wal_hook", zDb, z, 0, 0);
  /* Tcl_GetIntFromObj: an integer, else ret stays SQLITE_OK. */
  if( zRes ){
    char *zEnd = 0;
    long v = strtol(zRes, &zEnd, 0);
    while( zEnd && *zEnd && (*zEnd==' ' || *zEnd=='\t' || *zEnd=='\n') ) zEnd++;
    if( zEnd!=zRes && zEnd && *zEnd==0 ) ret = (int)v;
  }
  free(zRes);
  return ret;
}
static void hookTrace(void *p, const char *zSql){
  free(hookCall((int)(intptr_t)p, "trace", zSql, 0, 0, 0));
}

/* "hook DB KIND ON ?N?", or "hook DB dbhook UPDATE ROLLBACK WAL" */
static void hookRequest(Frame *f, Frame *o){
  sqlite3 *db = getdb(f, 1);
  int h = atoi(f->z[1]);
  const char *z = f->z[2];
  int on = atoi(f->z[3]);
  void *p = (void*)(intptr_t)h;
  if( !strcmp(z, "busy") ){
    sqlite3_busy_handler(db, on ? hookBusy : 0, on ? p : 0);
  }else if( !strcmp(z, "commit_hook") ){
    sqlite3_commit_hook(db, on ? hookCommit : 0, on ? p : 0);
  }else if( !strcmp(z, "progress") ){
    sqlite3_progress_handler(db, on ? atoi(f->z[4]) : 0, on ? hookProgress : 0, on ? p : 0);
  }else if( !strcmp(z, "dbhook") ){
    /* DbHookCmd: update, rollback and WAL hooks together */
    sqlite3_update_hook(db, on ? hookUpdate : 0, p);
    sqlite3_rollback_hook(db, atoi(f->z[4]) ? hookRollback : 0, p);
    sqlite3_wal_hook(db, atoi(f->z[5]) ? hookWal : 0, p);
  }else if( !strcmp(z, "trace") ){
    sqlite3_trace(db, on ? hookTrace : 0, p);
  }
  fr_str(o, "ok"); fr_int(o, 0);
}
