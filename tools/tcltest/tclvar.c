/* register_tclvar_module (src/test_tclvar.c) for the harness: the "tclvar"
** virtual table of the interpreter's global variables, whose TCL work is
** done by procs of testapi.tcl, called back over the pipe ("tcl lcall"
** and "tcl call").  Included by server.c; crates/tcltest/src/tclvar.rs is
** the port's twin.
*/

typedef struct tclvar_cursor tclvar_cursor;
struct tclvar_cursor {
  sqlite3_vtab_cursor base;
  Frame rows;     /* "ret" and triples: name, has-element, element */
  int iRow;       /* Current triple (from 0); past the end at EOF */
};

/* A call of TCL proc zProc with nArg words: the reply in *r (1 if "ret"). */
static int tvCall(const char *zOp, const char *zProc, int nArg, const char **azArg, Frame *r){
  Frame o = {0};
  fr_str(&o, "tcl"); fr_str(&o, zOp); fr_str(&o, zProc);
  for(int i=0; i<nArg; i++) fr_str(&o, azArg[i] ? azArg[i] : "");
  send(&o); fr_free(&o);
  return serve(r) && r->n>0 && !strcmp(r->z[0], "ret");
}

static int tclvarConnect(
  sqlite3 *db, void *pAux, int argc, const char *const*argv,
  sqlite3_vtab **ppVtab, char **pzErr
){
  sqlite3_vtab *pVtab;
  static const char zSchema[] =
     "CREATE TABLE x("
     "  name TEXT,"                       /* Base name */
     "  arrayname TEXT,"                  /* Array index */
     "  value TEXT,"                      /* Value */
     "  fullname TEXT PRIMARY KEY"        /* base(index) name */
     ") WITHOUT ROWID";
  (void)pAux; (void)argc; (void)argv; (void)pzErr;
  pVtab = sqlite3_malloc(sizeof(*pVtab));
  if( pVtab==0 ) return SQLITE_NOMEM;
  memset(pVtab, 0, sizeof(*pVtab));
  *ppVtab = pVtab;
  sqlite3_declare_vtab(db, zSchema);
  return SQLITE_OK;
}
static int tclvarDisconnect(sqlite3_vtab *pVtab){
  sqlite3_free(pVtab);
  return SQLITE_OK;
}
static int tclvarOpen(sqlite3_vtab *pVTab, sqlite3_vtab_cursor **ppCursor){
  tclvar_cursor *pCur = sqlite3_malloc(sizeof(tclvar_cursor));
  (void)pVTab;
  memset(pCur, 0, sizeof(*pCur));
  *ppCursor = &pCur->base;
  return SQLITE_OK;
}
static int tclvarClose(sqlite3_vtab_cursor *cur){
  tclvar_cursor *pCur = (tclvar_cursor *)cur;
  fr_free(&pCur->rows);
  sqlite3_free(pCur);
  return SQLITE_OK;
}
static int tclvarNext(sqlite3_vtab_cursor *cur){
  ((tclvar_cursor *)cur)->iRow++;
  return 0;
}
static int tclvarEof(sqlite3_vtab_cursor *cur){
  tclvar_cursor *pCur = (tclvar_cursor*)cur;
  return 1 + pCur->iRow*3 >= pCur->rows.n;
}
static int tclvarFilter(
  sqlite3_vtab_cursor *pVtabCursor,
  int idxNum, const char *idxStr,
  int argc, sqlite3_value **argv
){
  tclvar_cursor *pCur = (tclvar_cursor *)pVtabCursor;
  const char *az[5] = {"", "", "", "", ""};
  (void)idxNum; (void)argc;
  for(int i=0; idxStr[i]; i++){
    const char *z = (const char*)sqlite3_value_text(argv[i]);
    switch( idxStr[i] ){
      case 'e': az[0] = z; break;
      case 'm': az[1] = z; break;
      case 'g': az[2] = z; break;
      case 'r': az[3] = z; break;
      case 'l': az[4] = z; break;
    }
  }
  fr_free(&pCur->rows);
  memset(&pCur->rows, 0, sizeof(pCur->rows));
  pCur->iRow = 0;
  if( !tvCall("lcall", "::harness_tclvar_filter", 5, az, &pCur->rows) ){
    fr_free(&pCur->rows);
    memset(&pCur->rows, 0, sizeof(pCur->rows));
  }
  return SQLITE_OK;
}
/* Field k (0: name, 1: has-element, 2: element) of the current row. */
static const char *tvField(tclvar_cursor *pCur, int k){
  return pCur->rows.z[1 + pCur->iRow*3 + k] + 1;
}
static int tclvarColumn(sqlite3_vtab_cursor *cur, sqlite3_context *ctx, int i){
  tclvar_cursor *pCur = (tclvar_cursor*)cur;
  const char *z1 = tvField(pCur, 0);
  int bElem = atoi(tvField(pCur, 1));
  const char *z2 = bElem ? tvField(pCur, 2) : "";
  switch( i ){
    case 0: sqlite3_result_text(ctx, z1, -1, SQLITE_TRANSIENT); break;
    case 1: sqlite3_result_text(ctx, z2, -1, SQLITE_TRANSIENT); break;
    case 2: {
      Frame r = {0};
      const char *az[2] = {z1, z2};
      if( tvCall("call", "::harness_tclvar_value", 2, az, &r) && r.n>1 ){
        sqlite3_result_text(ctx, r.z[1]+1, -1, SQLITE_TRANSIENT);
      }
      fr_free(&r);
      break;
    }
    case 3: {
      if( bElem ){
        sqlite3_result_text(ctx, sqlite3_mprintf("%s(%s)", z1, z2), -1, sqlite3_free);
      }else{
        sqlite3_result_text(ctx, z1, -1, SQLITE_TRANSIENT);
      }
      break;
    }
  }
  return SQLITE_OK;
}
static int tclvarRowid(sqlite3_vtab_cursor *cur, sqlite_int64 *pRowid){
  (void)cur;
  *pRowid = 0;
  return SQLITE_OK;
}
static int tclvarAddToIdxstr(char *zStr, char x){
  int i;
  for(i=0; zStr[i]; i++){
    if( zStr[i]==x ) return 1;
  }
  zStr[i] = x;
  zStr[i+1] = '\0';
  return 0;
}
static int tclvarSetOmit(void){
  Frame r = {0};
  int res = 0;
  if( tvCall("call", "::harness_tclvar_setomit", 0, 0, &r) && r.n>1 ) res = atoi(r.z[1]+1);
  fr_free(&r);
  return res;
}
static int tclvarBestIndex(sqlite3_vtab *tab, sqlite3_index_info *pIdxInfo){
  char *zStr = sqlite3_malloc(32);
  int iStr = 0;
  (void)tab;
  if( zStr==0 ) return SQLITE_NOMEM;
  zStr[0] = '\0';
  for(int ii=0; ii<pIdxInfo->nConstraint; ii++){
    struct sqlite3_index_constraint const *pCons = &pIdxInfo->aConstraint[ii];
    struct sqlite3_index_constraint_usage *pUsage = &pIdxInfo->aConstraintUsage[ii];
    if( pCons->usable ){
      if( pCons->op==SQLITE_INDEX_CONSTRAINT_EQ && pCons->iColumn==0 ){
        if( 0==tclvarAddToIdxstr(zStr, 'e') ){
          pUsage->argvIndex = ++iStr;
          pUsage->omit = 0;
        }
      }
      if( pCons->op==SQLITE_INDEX_CONSTRAINT_MATCH && pCons->iColumn==0 ){
        if( 0==tclvarAddToIdxstr(zStr, 'm') ){
          pUsage->argvIndex = ++iStr;
          pUsage->omit = 1;
        }
      }
      if( pCons->op==SQLITE_INDEX_CONSTRAINT_GLOB && pCons->iColumn==2 ){
        if( 0==tclvarAddToIdxstr(zStr, 'g') ){
          pUsage->argvIndex = ++iStr;
          pUsage->omit = tclvarSetOmit();
        }
      }
      if( pCons->op==SQLITE_INDEX_CONSTRAINT_REGEXP && pCons->iColumn==2 ){
        if( 0==tclvarAddToIdxstr(zStr, 'r') ){
          pUsage->argvIndex = ++iStr;
          pUsage->omit = tclvarSetOmit();
        }
      }
      if( pCons->op==SQLITE_INDEX_CONSTRAINT_LIKE && pCons->iColumn==2 ){
        if( 0==tclvarAddToIdxstr(zStr, 'l') ){
          pUsage->argvIndex = ++iStr;
          pUsage->omit = tclvarSetOmit();
        }
      }
    }
  }
  pIdxInfo->idxStr = zStr;
  pIdxInfo->needToFreeIdxStr = 1;
  return SQLITE_OK;
}
static void tvSet(const char *zName, const char *zValue){
  Frame r = {0};
  const char *az[2] = {zName, zValue};
  if( zValue ){
    tvCall("call", "::harness_tclvar_set", 2, az, &r);
  }else{
    tvCall("call", "::harness_tclvar_unset", 1, az, &r);
  }
  fr_free(&r);
}
static int tclvarUpdate(sqlite3_vtab *tab, int argc, sqlite3_value **argv, sqlite_int64 *pRowid){
  (void)pRowid;
  if( argc==1 ){
    tvSet((const char*)sqlite3_value_text(argv[0]), 0);
    return SQLITE_OK;
  }
  if( sqlite3_value_type(argv[0])==SQLITE_NULL ){
    const char *zValue = (const char*)sqlite3_value_text(argv[4]);
    if( sqlite3_value_type(argv[5])!=SQLITE_TEXT ){
      tab->zErrMsg = sqlite3_mprintf("the 'fullname' column must be TEXT");
      return SQLITE_ERROR;
    }
    tvSet((const char*)sqlite3_value_text(argv[5]), zValue);
    return SQLITE_OK;
  }
  if( sqlite3_value_type(argv[0])==SQLITE_TEXT
   && sqlite3_value_type(argv[1])==SQLITE_TEXT
  ){
    const char *zOldName = (const char*)sqlite3_value_text(argv[0]);
    const char *zNewName = (const char*)sqlite3_value_text(argv[1]);
    const char *zValue = (const char*)sqlite3_value_text(argv[4]);
    if( strcmp(zOldName, zNewName)!=0 || zValue==0 ){
      tvSet(zOldName, 0);
    }
    if( zValue!=0 ){
      tvSet(zNewName, zValue);
    }
    return SQLITE_OK;
  }
  tab->zErrMsg = sqlite3_mprintf("prohibited TCL variable change");
  return SQLITE_ERROR;
}
static sqlite3_module tclvarModule = {
  0, tclvarConnect, tclvarConnect, tclvarBestIndex, tclvarDisconnect,
  tclvarDisconnect, tclvarOpen, tclvarClose, tclvarFilter, tclvarNext,
  tclvarEof, tclvarColumn, tclvarRowid, tclvarUpdate,
  0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
};
