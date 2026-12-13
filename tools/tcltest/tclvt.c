/* register_tcl_module (src/test_bestindex.c) for the harness: a virtual
** table module whose methods run a TCL command, called back over the pipe
** ("vt MODE CMD METHOD WORD...", see testapi.tcl).  Included by server.c.
** crates/tcltest/src/tclvt.rs is the port's twin.
*/

typedef struct tcl_vtab tcl_vtab;
typedef struct tcl_cursor tcl_cursor;
typedef struct TestFindFunction TestFindFunction;

struct tcl_vtab {
  sqlite3_vtab base;
  char *zCmd;
  TestFindFunction *pFindFunctionList;
  sqlite3 *db;
};
struct tcl_cursor {
  sqlite3_vtab_cursor base;
  sqlite3_stmt *pStmt;
};
struct TestFindFunction {
  tcl_vtab *pTab;
  char *zName;
  TestFindFunction *pNext;
};

/* The index info of the xBestIndex running (its "bestindexN" handle). */
static sqlite3_index_info *tvtIdx = 0;
static int tvtNext = 43;

static void tvtWord(Frame *o, const char *z){
  fr_tagged(o, 't', z ? z : "", z ? (int)strlen(z) : 0);
}

/* Call method zMethod of command zCmd with nWord words (already in *o
** after the method).  The reply is left in *r: 1 if it is "ret". */
static int tvtCall(Frame *o, Frame *r){
  send(o); fr_free(o);
  if( !serve(r) ) return 0;
  return r->n>0 && !strcmp(r->z[0], "ret");
}
static void tvtStart(Frame *o, const char *zMode, tcl_vtab *pTab, const char *zMethod){
  fr_str(o, "vt"); fr_str(o, zMode); fr_str(o, pTab->zCmd); fr_str(o, zMethod);
}
static char *tvtErr(Frame *r){
  return sqlite3_mprintf("%s", r->n>1 ? r->z[1] : "harness: connection lost");
}

static void tclDequote(char *z){
  char q = z[0];
  if( q=='[' || q=='\'' || q=='"' || q=='`' ){
    int iIn = 1;
    int iOut = 0;
    if( q=='[' ) q = ']';
    while( z[iIn] ){
      if( z[iIn]==q ){
        if( z[iIn+1]!=q ){ iIn++; break; }
        iIn += 2;
        z[iOut++] = q;
      }else{
        z[iOut++] = z[iIn++];
      }
    }
    z[iOut] = '\0';
  }
}

static int tclConnect(
  sqlite3 *db, void *pAux, int argc, const char *const*argv,
  sqlite3_vtab **ppVtab, char **pzErr
){
  const char *zDefault = (const char*)pAux;
  tcl_vtab *pTab;
  int rc = SQLITE_OK;
  Frame o = {0}, r = {0};

  if( argc!=4 && (argc!=3 || zDefault==0) ){
    *pzErr = sqlite3_mprintf("wrong number of arguments");
    return SQLITE_ERROR;
  }
  pTab = (tcl_vtab*)sqlite3_malloc64(sizeof(tcl_vtab));
  memset(pTab, 0, sizeof(tcl_vtab));
  if( argc==4 ){
    pTab->zCmd = sqlite3_mprintf("%s", argv[3]);
    tclDequote(pTab->zCmd);
  }else{
    pTab->zCmd = sqlite3_mprintf("%s", zDefault);
  }
  pTab->db = db;

  tvtStart(&o, "s", pTab, "xConnect");
  if( !tvtCall(&o, &r) ){
    *pzErr = tvtErr(&r);
    rc = sqlite3_stricmp(*pzErr, "database schema has changed")==0 ? SQLITE_SCHEMA : SQLITE_ERROR;
  }else{
    rc = sqlite3_declare_vtab(db, r.z[1]+1);
    if( rc!=SQLITE_OK ){
      *pzErr = sqlite3_mprintf("declare_vtab: %s", sqlite3_errmsg(db));
    }
  }
  fr_free(&r);
  if( rc!=SQLITE_OK ){
    sqlite3_free(pTab->zCmd);
    sqlite3_free(pTab);
    pTab = 0;
  }
  *ppVtab = pTab ? &pTab->base : 0;
  return rc;
}

static int tclDisconnect(sqlite3_vtab *pVtab){
  tcl_vtab *pTab = (tcl_vtab*)pVtab;
  while( pTab->pFindFunctionList ){
    TestFindFunction *p = pTab->pFindFunctionList;
    pTab->pFindFunctionList = p->pNext;
    sqlite3_free(p->zName);
    sqlite3_free(p);
  }
  sqlite3_free(pTab->zCmd);
  sqlite3_free(pTab);
  return SQLITE_OK;
}

static int tclOpen(sqlite3_vtab *pVTab, sqlite3_vtab_cursor **ppCursor){
  tcl_cursor *pCur = sqlite3_malloc(sizeof(tcl_cursor));
  (void)pVTab;
  memset(pCur, 0, sizeof(tcl_cursor));
  *ppCursor = &pCur->base;
  return SQLITE_OK;
}
static int tclClose(sqlite3_vtab_cursor *cur){
  tcl_cursor *pCur = (tcl_cursor *)cur;
  sqlite3_finalize(pCur->pStmt);
  sqlite3_free(pCur);
  return SQLITE_OK;
}

static int tclNext(sqlite3_vtab_cursor *pVtabCursor){
  tcl_cursor *pCsr = (tcl_cursor*)pVtabCursor;
  if( pCsr->pStmt ){
    tcl_vtab *pTab = (tcl_vtab*)(pVtabCursor->pVtab);
    int rc = sqlite3_step(pCsr->pStmt);
    if( rc!=SQLITE_ROW ){
      rc = sqlite3_finalize(pCsr->pStmt);
      pCsr->pStmt = 0;
      if( rc!=SQLITE_OK ){
        /* As test_bestindex.c: the message is left, the result is OK. */
        sqlite3_free(pTab->base.zErrMsg);
        pTab->base.zErrMsg = sqlite3_mprintf("%s", sqlite3_errmsg(pTab->db));
      }
    }
  }
  return SQLITE_OK;
}

static int tclFilter(
  sqlite3_vtab_cursor *pVtabCursor,
  int idxNum, const char *idxStr,
  int argc, sqlite3_value **argv
){
  tcl_cursor *pCsr = (tcl_cursor*)pVtabCursor;
  tcl_vtab *pTab = (tcl_vtab*)(pVtabCursor->pVtab);
  Frame o = {0}, r = {0};
  int ii, rc;
  char b[32];

  tvtStart(&o, "f", pTab, "xFilter");
  snprintf(b, sizeof b, "%d", idxNum); tvtWord(&o, b);
  tvtWord(&o, idxStr);
  snprintf(b, sizeof b, "l%d", argc); fr_str(&o, b);
  for(ii=0; ii<argc; ii++){
    const char *zVal = (const char*)sqlite3_value_text(argv[ii]);
    if( zVal==0 ){
      Frame l = {0};
      sqlite3_value *pMem;
      int n = 0;
      for(rc=sqlite3_vtab_in_first(argv[ii], &pMem);
          rc==SQLITE_OK && pMem;
          rc=sqlite3_vtab_in_next(argv[ii], &pMem)
      ){
        tvtWord(&l, (const char*)sqlite3_value_text(pMem));
        n++;
      }
      snprintf(b, sizeof b, "l%d", n); fr_str(&o, b);
      for(int k=0; k<l.n; k++) fr_add(&o, l.z[k], l.len[k]);
      fr_free(&l);
    }else{
      tvtWord(&o, zVal);
    }
  }

  rc = SQLITE_OK;
  if( !tvtCall(&o, &r) ){
    rc = SQLITE_ERROR;
    pTab->base.zErrMsg = tvtErr(&r);
  }else{
    for(ii=1; rc==SQLITE_OK && ii+1<r.n; ii+=2){
      const char *zCmd = r.z[ii];
      const char *zArg = r.z[ii+1];
      if( sqlite3_stricmp("sql", zCmd)==0 ){
        rc = sqlite3_prepare_v2(pTab->db, zArg, -1, &pCsr->pStmt, 0);
        if( rc!=SQLITE_OK ){
          pTab->base.zErrMsg = sqlite3_mprintf("unexpected: %s", sqlite3_errmsg(pTab->db));
        }
      }else{
        rc = SQLITE_ERROR;
        pTab->base.zErrMsg = sqlite3_mprintf("unexpected: %s", zCmd);
      }
    }
  }
  fr_free(&r);
  if( rc==SQLITE_OK ) rc = tclNext(pVtabCursor);
  return rc;
}

static int tclColumn(sqlite3_vtab_cursor *pVtabCursor, sqlite3_context *ctx, int i){
  tcl_cursor *pCsr = (tcl_cursor*)pVtabCursor;
  sqlite3_result_value(ctx, sqlite3_column_value(pCsr->pStmt, i+1));
  return SQLITE_OK;
}
static int tclRowid(sqlite3_vtab_cursor *pVtabCursor, sqlite_int64 *pRowid){
  tcl_cursor *pCsr = (tcl_cursor*)pVtabCursor;
  *pRowid = sqlite3_column_int64(pCsr->pStmt, 0);
  return SQLITE_OK;
}
static int tclEof(sqlite3_vtab_cursor *pVtabCursor){
  tcl_cursor *pCsr = (tcl_cursor*)pVtabCursor;
  return (pCsr->pStmt==0);
}

/* "bestindex SUB ARGS..." from the script of xBestIndex, through its
** handle. */
static void tvtBestIndexRequest(Frame *f, Frame *o){
  sqlite3_index_info *p = tvtIdx;
  const char *zSub = f->n>1 ? f->z[1] : "";
  if( p==0 ){
    fr_str(o,"err"); fr_int(o,1); fr_str(o,"harness: no xBestIndex running");
    return;
  }
  fr_str(o, "ok");
  if( !strcmp(zSub, "constraints") ){
    for(int ii=0; ii<p->nConstraint; ii++){
      const struct sqlite3_index_constraint *pCons = &p->aConstraint[ii];
      const char *zOp = 0;
      switch( pCons->op ){
        case SQLITE_INDEX_CONSTRAINT_EQ: zOp = "eq"; break;
        case SQLITE_INDEX_CONSTRAINT_GT: zOp = "gt"; break;
        case SQLITE_INDEX_CONSTRAINT_LE: zOp = "le"; break;
        case SQLITE_INDEX_CONSTRAINT_LT: zOp = "lt"; break;
        case SQLITE_INDEX_CONSTRAINT_GE: zOp = "ge"; break;
        case SQLITE_INDEX_CONSTRAINT_MATCH: zOp = "match"; break;
        case SQLITE_INDEX_CONSTRAINT_LIKE: zOp = "like"; break;
        case SQLITE_INDEX_CONSTRAINT_GLOB: zOp = "glob"; break;
        case SQLITE_INDEX_CONSTRAINT_REGEXP: zOp = "regexp"; break;
        case SQLITE_INDEX_CONSTRAINT_NE: zOp = "ne"; break;
        case SQLITE_INDEX_CONSTRAINT_ISNOT: zOp = "isnot"; break;
        case SQLITE_INDEX_CONSTRAINT_ISNOTNULL: zOp = "isnotnull"; break;
        case SQLITE_INDEX_CONSTRAINT_ISNULL: zOp = "isnull"; break;
        case SQLITE_INDEX_CONSTRAINT_IS: zOp = "is"; break;
        case SQLITE_INDEX_CONSTRAINT_LIMIT: zOp = "limit"; break;
        case SQLITE_INDEX_CONSTRAINT_OFFSET: zOp = "offset"; break;
      }
      if( zOp ) fr_str(o, zOp); else fr_int(o, pCons->op);
      fr_int(o, pCons->iColumn);
      fr_int(o, pCons->usable);
    }
  }else if( !strcmp(zSub, "orderby") ){
    for(int ii=0; ii<p->nOrderBy; ii++){
      fr_int(o, p->aOrderBy[ii].iColumn);
      fr_int(o, p->aOrderBy[ii].desc);
    }
  }else if( !strcmp(zSub, "mask") ){
    fr_int(o, (long long)p->colUsed);
  }else if( !strcmp(zSub, "distinct") ){
    fr_int(o, sqlite3_vtab_distinct(p));
  }else if( !strcmp(zSub, "in") ){
    fr_int(o, sqlite3_vtab_in(p, atoi(f->z[2]), atoi(f->z[3])));
  }else if( !strcmp(zSub, "rhs_value") ){
    sqlite3_value *pVal = 0;
    int rc = sqlite3_vtab_rhs_value(p, atoi(f->z[2]), &pVal);
    if( rc!=SQLITE_OK && rc!=SQLITE_NOTFOUND ){
      fr_free(o); fr_str(o, "err"); fr_int(o, rc);
    }else if( pVal ){
      tvtWord(o, (const char*)sqlite3_value_text(pVal));
    }else{
      fr_str(o, "n");
    }
  }else if( !strcmp(zSub, "collation") ){
    const char *z = sqlite3_vtab_collation(p, atoi(f->z[2]));
    fr_str(o, z ? z : "");
  }
}

static int tclBestIndex(sqlite3_vtab *tab, sqlite3_index_info *pIdxInfo){
  tcl_vtab *pTab = (tcl_vtab*)tab;
  int rc = SQLITE_OK;
  char zHdl[24];
  Frame o = {0}, r = {0};
  sqlite3_index_info *pSaved = tvtIdx;

  snprintf(zHdl, sizeof zHdl, "bestindex%d", tvtNext++);
  tvtStart(&o, "b", pTab, "xBestIndex");
  tvtWord(&o, zHdl);
  tvtIdx = pIdxInfo;
  int ok = tvtCall(&o, &r);
  tvtIdx = pSaved;

  if( !ok ){
    rc = SQLITE_ERROR;
    pTab->base.zErrMsg = tvtErr(&r);
  }else{
    int ii;
    int iArgv = 1;
    for(ii=1; rc==SQLITE_OK && ii+1<r.n; ii+=2){
      const char *zCmd = r.z[ii];
      const char *p = r.z[ii+1];
      if( !strcmp("error", zCmd) ){
        rc = SQLITE_ERROR;
        pTab->base.zErrMsg = sqlite3_mprintf("%s", p);
      }else if( !strcmp("cost", zCmd) ){
        pIdxInfo->estimatedCost = strtod(p, 0);
      }else if( !strcmp("orderby", zCmd) ){
        pIdxInfo->orderByConsumed = atoi(p);
      }else if( !strcmp("idxnum", zCmd) ){
        pIdxInfo->idxNum = atoi(p);
      }else if( !strcmp("idxstr", zCmd) ){
        sqlite3_free(pIdxInfo->idxStr);
        pIdxInfo->idxStr = sqlite3_mprintf("%s", p);
        pIdxInfo->needToFreeIdxStr = 1;
      }else if( !strcmp("rows", zCmd) ){
        pIdxInfo->estimatedRows = (sqlite3_int64)atoll(p);
      }else if( !strcmp("use", zCmd) || !strcmp("omit", zCmd) ){
        int iCons = atoi(p);
        if( iCons<0 || iCons>=pIdxInfo->nConstraint ){
          rc = SQLITE_ERROR;
          pTab->base.zErrMsg = sqlite3_mprintf("unexpected: %d", iCons);
        }else{
          pIdxInfo->aConstraintUsage[iCons].argvIndex = iArgv++;
          pIdxInfo->aConstraintUsage[iCons].omit = (zCmd[0]=='o');
        }
      }else if( !strcmp("constraint", zCmd) ){
        rc = SQLITE_CONSTRAINT;
        pTab->base.zErrMsg = sqlite3_mprintf("%s", p);
      }else{
        rc = SQLITE_ERROR;
        pTab->base.zErrMsg = sqlite3_mprintf("unexpected: %s", zCmd);
      }
    }
  }
  fr_free(&r);
  return rc;
}

static void tclFunction(sqlite3_context *pCtx, int nArg, sqlite3_value **apArg){
  TestFindFunction *p = (TestFindFunction*)sqlite3_user_data(pCtx);
  Frame o = {0}, r = {0};
  tvtStart(&o, "r", p->pTab, "function");
  tvtWord(&o, p->zName);
  for(int ii=0; ii<nArg; ii++) tvtWord(&o, (const char*)sqlite3_value_text(apArg[ii]));
  tvtCall(&o, &r);
  if( r.n>1 ){
    sqlite3_result_text(pCtx, r.z[1]+1, r.len[1]-1, SQLITE_TRANSIENT);
  }else{
    sqlite3_result_text(pCtx, "", 0, SQLITE_TRANSIENT);
  }
  fr_free(&r);
}

static int tclFindFunction(
  sqlite3_vtab *tab, int nArg, const char *zName,
  void (**pxFunc)(sqlite3_context*,int,sqlite3_value**), void **ppArg
){
  tcl_vtab *pTab = (tcl_vtab*)tab;
  Frame o = {0}, r = {0};
  char b[32];
  int iRet = 0;
  tvtStart(&o, "n", pTab, "xFindFunction");
  snprintf(b, sizeof b, "%d", nArg); tvtWord(&o, b);
  tvtWord(&o, zName);
  if( tvtCall(&o, &r) && r.n>1 ) iRet = atoi(r.z[1]+1);
  fr_free(&r);
  if( iRet>0 ){
    TestFindFunction *pNew = (TestFindFunction*)sqlite3_malloc64(sizeof(*pNew));
    pNew->zName = sqlite3_mprintf("%s", zName);
    pNew->pTab = pTab;
    pNew->pNext = pTab->pFindFunctionList;
    pTab->pFindFunctionList = pNew;
    *ppArg = (void*)pNew;
    *pxFunc = tclFunction;
  }
  return iRet;
}

static int tclUpdate(sqlite3_vtab *tab, int nArg, sqlite3_value **apVal, sqlite3_int64 *piRowid){
  tcl_vtab *pTab = (tcl_vtab*)tab;
  Frame o = {0}, r = {0};
  int rc = SQLITE_OK;
  (void)nArg; (void)apVal;
  tvtStart(&o, "i", pTab, "xUpdate");
  if( tvtCall(&o, &r) && r.n>1 ){
    *piRowid = atoll(r.z[1]+1);
  }else{
    tab->zErrMsg = tvtErr(&r);
    rc = SQLITE_ERROR;
  }
  fr_free(&r);
  return rc;
}

static sqlite3_module tclModule = {
  0, tclConnect, tclConnect, tclBestIndex, tclDisconnect, tclDisconnect,
  tclOpen, tclClose, tclFilter, tclNext, tclEof, tclColumn, tclRowid,
  0, 0, 0, 0, 0, tclFindFunction, 0, 0, 0, 0, 0, 0
};
static sqlite3_module tclModuleUpdate = {
  0, tclConnect, tclConnect, tclBestIndex, tclDisconnect, tclDisconnect,
  tclOpen, tclClose, tclFilter, tclNext, tclEof, tclColumn, tclRowid,
  tclUpdate, 0, 0, 0, 0, tclFindFunction, 0, 0, 0, 0, 0, 0
};

/* "tclmod DB ?DEFAULT?" */
static void tvtRegister(Frame *f, Frame *o){
  sqlite3 *db = getdb(f, 1);
  char *zDefault = f->n>2 ? sqlite3_mprintf("%s", f->z[2]) : 0;
  int rc = sqlite3_create_module_v2(db, "tcl", zDefault ? &tclModuleUpdate : &tclModule,
                                    zDefault, sqlite3_free);
  fr_str(o, "ok"); fr_int(o, rc);
}
