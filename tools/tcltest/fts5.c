/* The FTS5 test commands (ext/fts5/fts5_tcl.c) for the harness.  Included
** by server.c; crates/tcltest/src/fts5.rs is the port's twin.
**
** A TCL auxiliary function is called back as "f5tcall ID HANDLE VALUE...";
** its script reaches the Fts5ExtensionApi with "f5tapi HANDLE SUB ARG..."
** requests.  The scripts of xTokenize and xQueryPhrase are called back as
** "f5tcb TOKEN START END" and "f5tqp HANDLE" (the harness knows which
** script).  A TCL tokenizer is called back as "f5ttok create ID ARG..."
** and "f5ttok tok SCRIPT FLAGS TEXT"; its script returns tokens with
** "f5ttoken COLOCATED TOKEN START END" and asks for the locale with
** "f5tlocale".
*/
#include "fts5.h"

extern int sqlite3Fts5TestRegisterMatchinfo(sqlite3*);
extern int sqlite3Fts5TestRegisterTok(sqlite3*, fts5_api*);

/* fts5_api of connection db (f5tDbAndApi), or 0 with the reply
** "err error: MSG" in *o. */
static fts5_api *f5tApi(sqlite3 *db, Frame *o){
  sqlite3_stmt *pStmt = 0;
  fts5_api *pApi = 0;
  if( sqlite3_prepare_v2(db, "SELECT fts5(?1)", -1, &pStmt, 0)==SQLITE_OK ){
    sqlite3_bind_pointer(pStmt, 1, (void*)&pApi, "fts5_api_ptr", 0);
    sqlite3_step(pStmt);
    if( sqlite3_finalize(pStmt)!=SQLITE_OK ) pApi = 0;
  }
  if( pApi==0 ){
    char *z = sqlite3_mprintf("error: %s", sqlite3_errmsg(db));
    fr_str(o, "err"); fr_str(o, z); sqlite3_free(z);
  }
  return pApi;
}

/* The API handles of the calls running ("f5t_N", "f5t_2_N"). */
typedef struct F5tActive F5tActive;
struct F5tActive {
  char zName[64];
  const Fts5ExtensionApi *pApi;
  Fts5Context *pFts;
  F5tActive *pPrev;
};
static F5tActive *f5tActive = 0;
static sqlite3_int64 f5tNextCmd = 0;
static sqlite3_int64 f5tNextCmd2 = 0;

/* f5tResultToErrorCode */
static int f5tResultCode(Frame *r){
  if( r->n<2 || strcmp(r->z[0], "ret") ) return SQLITE_ERROR;
  const char *z = r->z[1]+1;
  if( !sqlite3_stricmp(z, "SQLITE_DONE") ) return SQLITE_DONE;
  if( !sqlite3_stricmp(z, "SQLITE_ERROR") ) return SQLITE_ERROR;
  if( !sqlite3_stricmp(z, "SQLITE_OK") || z[0]==0 ) return SQLITE_OK;
  return SQLITE_ERROR;
}

/* xTokenizeCb: "f5tcb TOKEN START END" */
static int f5tTokenizeCb(void *pCtx, int tflags, const char *z, int n, int iStart, int iEnd){
  Frame o = {0}, r = {0};
  (void)pCtx; (void)tflags;
  fr_str(&o, "f5tcb"); fr_add(&o, z, n); fr_int(&o, iStart); fr_int(&o, iEnd);
  send(&o); fr_free(&o);
  int rc = serve(&r) ? f5tResultCode(&r) : SQLITE_ERROR;
  fr_free(&r);
  return rc;
}

/* xQueryPhraseCb: "f5tqp HANDLE" */
static int f5tQueryPhraseCb(const Fts5ExtensionApi *pApi, Fts5Context *pFts, void *pCtx){
  F5tActive a;
  Frame o = {0}, r = {0};
  (void)pCtx;
  snprintf(a.zName, sizeof a.zName, "f5t_2_%lld", f5tNextCmd2++);
  a.pApi = pApi; a.pFts = pFts; a.pPrev = f5tActive; f5tActive = &a;
  fr_str(&o, "f5tqp"); fr_str(&o, a.zName);
  send(&o); fr_free(&o);
  int rc = serve(&r) ? f5tResultCode(&r) : SQLITE_ERROR;
  fr_free(&r);
  f5tActive = a.pPrev;
  return rc;
}

/* Auxiliary data: a value of the script, or an integer. */
static void f5tAuxFree(void *p){ sqlite3_free(p); }

static void f5tErr(Frame *o, int rc){
  fr_free(o); fr_str(o, "err"); fr_int(o, rc);
}

/* "f5tapi HANDLE SUB ARG...": xF5tApi.  The reply is "ok VALUE...",
** "err RC", or for xTokenize and xQueryPhrase "rc RC". */
static void f5tApiRequest(Frame *f, Frame *o){
  F5tActive *a;
  for(a=f5tActive; a && strcmp(a->zName, f->z[1]); a=a->pPrev);
  if( a==0 ){
    fr_str(o, "err"); fr_str(o, "harness: no such handle"); return;
  }
  const Fts5ExtensionApi *pApi = a->pApi;
  Fts5Context *pFts = a->pFts;
  const char *zSub = f->z[2];
  int i2 = f->n>3 ? atoi(f->z[3]) : 0;
  int i3 = f->n>4 ? atoi(f->z[4]) : 0;
  int rc = SQLITE_OK;
  fr_str(o, "ok");
  if( !strcmp(zSub, "xColumnCount") ){
    fr_int(o, pApi->xColumnCount(pFts));
  }else if( !strcmp(zSub, "xRowCount") ){
    sqlite3_int64 n;
    rc = pApi->xRowCount(pFts, &n);
    if( rc==SQLITE_OK ) fr_int(o, n);
  }else if( !strcmp(zSub, "xColumnTotalSize") ){
    sqlite3_int64 n;
    rc = pApi->xColumnTotalSize(pFts, i2, &n);
    if( rc==SQLITE_OK ) fr_int(o, n);
  }else if( !strcmp(zSub, "xTokenize") ){
    rc = pApi->xTokenize(pFts, f->z[3], f->len[3], 0, f5tTokenizeCb);
    fr_free(o); fr_str(o, "rc"); fr_int(o, rc);
    return;
  }else if( !strcmp(zSub, "xPhraseCount") ){
    fr_int(o, pApi->xPhraseCount(pFts));
  }else if( !strcmp(zSub, "xPhraseSize") ){
    fr_int(o, pApi->xPhraseSize(pFts, i2));
  }else if( !strcmp(zSub, "xInstCount") ){
    int n;
    rc = pApi->xInstCount(pFts, &n);
    if( rc==SQLITE_OK ) fr_int(o, n);
  }else if( !strcmp(zSub, "xInst") ){
    int ip, ic, io;
    rc = pApi->xInst(pFts, i2, &ip, &ic, &io);
    if( rc==SQLITE_OK ){ fr_int(o, ip); fr_int(o, ic); fr_int(o, io); }
  }else if( !strcmp(zSub, "xRowid") ){
    fr_int(o, pApi->xRowid(pFts));
  }else if( !strcmp(zSub, "xColumnText") ){
    const char *z = 0; int n = 0;
    rc = pApi->xColumnText(pFts, i2, &z, &n);
    if( rc==SQLITE_OK ) fr_add(o, z ? z : "", n);
  }else if( !strcmp(zSub, "xColumnSize") ){
    int n = 0;
    rc = pApi->xColumnSize(pFts, i2, &n);
    if( rc==SQLITE_OK ) fr_int(o, n);
  }else if( !strcmp(zSub, "xQueryPhrase") ){
    rc = pApi->xQueryPhrase(pFts, i2, 0, f5tQueryPhraseCb);
    fr_free(o); fr_str(o, "rc"); fr_int(o, rc);
    return;
  }else if( !strcmp(zSub, "xSetAuxdata") ){
    /* The value, with a 'v' in front. */
    char *p = sqlite3_malloc(f->len[3]+2);
    p[0] = 'v'; memcpy(&p[1], f->z[3], f->len[3]+1);
    rc = pApi->xSetAuxdata(pFts, p, f5tAuxFree);
  }else if( !strcmp(zSub, "xGetAuxdata") ){
    char *p = (char*)pApi->xGetAuxdata(pFts, i2);
    if( p && ((intptr_t)p)>0x10000 ){
      fr_str(o, p+1);
      if( i2 ) f5tAuxFree(p);
    }
  }else if( !strcmp(zSub, "xSetAuxdataInt") ){
    rc = pApi->xSetAuxdata(pFts, (void*)(intptr_t)i2, 0);
  }else if( !strcmp(zSub, "xGetAuxdataInt") ){
    fr_int(o, (int)(intptr_t)pApi->xGetAuxdata(pFts, i2));
  }else if( !strcmp(zSub, "phraselist") ){
    /* xPhraseFirst/xPhraseNext: every (column, offset). */
    Fts5PhraseIter it; int iCol, iOff;
    rc = pApi->xPhraseFirst(pFts, i2, &it, &iCol, &iOff);
    if( rc==SQLITE_OK ){
      for(; iCol>=0; pApi->xPhraseNext(pFts, &it, &iCol, &iOff)){
        fr_int(o, iCol); fr_int(o, iOff);
      }
    }
  }else if( !strcmp(zSub, "phrasecols") ){
    Fts5PhraseIter it; int iCol;
    rc = pApi->xPhraseFirstColumn(pFts, i2, &it, &iCol);
    if( rc==SQLITE_OK ){
      for(; iCol>=0; pApi->xPhraseNextColumn(pFts, &it, &iCol)) fr_int(o, iCol);
    }
  }else if( !strcmp(zSub, "xQueryToken") ){
    const char *z = 0; int n = 0;
    rc = pApi->xQueryToken(pFts, i2, i3, &z, &n);
    if( rc==SQLITE_OK ) fr_add(o, z ? z : "", n);
  }else if( !strcmp(zSub, "xInstToken") ){
    const char *z = 0; int n = 0;
    rc = pApi->xInstToken(pFts, i2, i3, &z, &n);
    if( rc==SQLITE_OK ) fr_add(o, z ? z : "", n);
  }else if( !strcmp(zSub, "xColumnLocale") ){
    const char *z = 0; int n = 0;
    rc = pApi->xColumnLocale(pFts, i2, &z, &n);
    if( rc==SQLITE_OK && z ) fr_add(o, z, n);
  }else{
    fr_free(o); fr_str(o, "err"); fr_str(o, "harness: unknown sub-command");
    return;
  }
  if( rc!=SQLITE_OK ) f5tErr(o, rc);
}

/* xF5tFunction: "f5tcall ID HANDLE VALUE..." */
static void f5tFunction(
  const Fts5ExtensionApi *pApi, Fts5Context *pFts, sqlite3_context *pCtx,
  int nVal, sqlite3_value **apVal
){
  F5tActive a;
  Frame o = {0}, r = {0};
  snprintf(a.zName, sizeof a.zName, "f5t_%lld", f5tNextCmd++);
  a.pApi = pApi; a.pFts = pFts; a.pPrev = f5tActive; f5tActive = &a;
  fr_str(&o, "f5tcall"); fr_int(&o, (long long)(intptr_t)pApi->xUserData(pFts));
  fr_str(&o, a.zName);
  for(int i=0; i<nVal; i++) fr_value(&o, apVal[i]);
  send(&o); fr_free(&o);
  int ok = serve(&r);
  f5tActive = a.pPrev;
  if( ok && !strcmp(r.z[0], "ret") && r.n>1 ){
    const char *v = r.z[1]; int n = r.len[1]-1;
    switch( v[0] ){
      case 'i': sqlite3_result_int64(pCtx, atoll(v+1)); break;
      case 'r': sqlite3_result_double(pCtx, getd(v+1)); break;
      case 'b': sqlite3_result_blob(pCtx, v+1, n, SQLITE_TRANSIENT); break;
      default: sqlite3_result_text(pCtx, v+1, n, SQLITE_TRANSIENT); break;
    }
  }else{
    sqlite3_result_error(pCtx, r.n>1 ? r.z[1] : "", -1);
  }
  fr_free(&r);
}

/* "f5tfunc DB NAME ID": sqlite3_fts5_create_function.  "ok RC MSG" */
static void f5tCreateFunction(Frame *f, Frame *o){
  sqlite3 *db = getdb(f, 1);
  fts5_api *pApi = f5tApi(db, o);
  if( pApi==0 ) return;
  int rc = pApi->xCreateFunction(pApi, f->z[2], (void*)(intptr_t)atoll(f->z[3]), f5tFunction, 0);
  fr_str(o, "ok"); fr_int(o, rc); fr_str(o, sqlite3_errmsg(db));
}

/* "f5ttokenize SUBST DB NAME-AND-ARGS... TEXT": sqlite3_fts5_tokenize.
** The reply is "ok TOKEN A B ..." or "err MSG". */
static int f5tTokenizeCb2(void *pCtx, int tflags, const char *z, int n, int iStart, int iEnd){
  Frame *o = (Frame*)pCtx;
  (void)tflags;
  fr_add(o, z, n);
  if( o->z[0][0]=='s' ){
    fr_add(o, &o->z[1][iStart], iEnd-iStart);
  }else{
    fr_int(o, iStart); fr_int(o, iEnd);
  }
  return SQLITE_OK;
}
static void f5tTokenizeRequest(Frame *f, Frame *o){
  int bSubst = atoi(f->z[1]);
  sqlite3 *db = getdb(f, 2);
  fts5_api *pApi = f5tApi(db, o);
  if( pApi==0 ) return;
  int nArg = f->n - 4;
  const char **azArg = (const char**)&f->z[3];
  const char *zText = f->z[f->n-1];
  int nText = f->len[f->n-1];
  void *pUser = 0;
  fts5_tokenizer tok;
  Fts5Tokenizer *pTok = 0;
  if( nArg==0 ){ fr_str(o, "err"); fr_str(o, "no such tokenizer: "); return; }
  if( pApi->xFindTokenizer(pApi, azArg[0], &pUser, &tok)!=SQLITE_OK ){
    char *z = sqlite3_mprintf("no such tokenizer: %s", azArg[0]);
    fr_str(o, "err"); fr_str(o, z); sqlite3_free(z);
    return;
  }
  if( tok.xCreate(pUser, &azArg[1], nArg-1, &pTok)!=SQLITE_OK ){
    fr_str(o, "err"); fr_str(o, "error in tokenizer.xCreate()"); return;
  }
  /* The tokens are gathered in a frame whose first field says whether to
  ** substitute ("s") and whose second is the text. */
  Frame t = {0};
  fr_str(&t, bSubst ? "s" : "o"); fr_add(&t, zText, nText);
  int rc = tok.xTokenize(pTok, (void*)&t, FTS5_TOKENIZE_DOCUMENT, zText, nText, f5tTokenizeCb2);
  tok.xDelete(pTok);
  if( rc!=SQLITE_OK ){
    fr_str(o, "err"); fr_str(o, "error in tokenizer.xTokenize()");
  }else{
    fr_str(o, "ok");
    for(int i=2; i<t.n; i++) fr_add(o, t.z[i], t.len[i]);
  }
  fr_free(&t);
}

/* ---- TCL tokenizers (sqlite3_fts5_create_tokenizer) ---- */
typedef struct F5tTokMod F5tTokMod;
typedef struct F5tTokInst F5tTokInst;
struct F5tTokMod {
  long long id;                /* The harness's script */
  void *pParentCtx;
  fts5_tokenizer_v2 parent_v2;
  fts5_tokenizer parent;
};
struct F5tTokInst {
  char *zScript;               /* The instance's script (the create result) */
  F5tTokMod *pMod;
  Fts5Tokenizer *pParent;
  const char *pLocale;
  int nLocale;
};
/* F5tTokenizerContext: where sqlite3_fts5_token sends its tokens. */
static struct {
  void *pCtx;
  int (*xToken)(void*, int, const char*, int, int, int);
  F5tTokInst *pInst;
} f5tTokCtx;

static int f5tTokCreate(void *pCtx, const char **azArg, int nArg, Fts5Tokenizer **ppOut){
  F5tTokMod *pMod = (F5tTokMod*)pCtx;
  Fts5Tokenizer *pParent = 0;
  int rc = SQLITE_OK;
  if( pMod->parent_v2.xCreate ){
    rc = pMod->parent_v2.xCreate(pMod->pParentCtx, 0, 0, &pParent);
  }
  if( pMod->parent.xCreate ){
    rc = pMod->parent.xCreate(pMod->pParentCtx, 0, 0, &pParent);
  }
  if( rc!=SQLITE_OK ) return rc;
  Frame o = {0}, r = {0};
  fr_str(&o, "f5ttok"); fr_str(&o, "create"); fr_int(&o, pMod->id);
  for(int i=0; i<nArg; i++) fr_str(&o, azArg[i]);
  send(&o); fr_free(&o);
  if( !serve(&r) || strcmp(r.z[0], "ret") ) rc = 1;   /* TCL_ERROR */
  if( rc==SQLITE_OK ){
    F5tTokInst *p = (F5tTokInst*)sqlite3_malloc(sizeof(F5tTokInst));
    memset(p, 0, sizeof(*p));
    p->zScript = sqlite3_mprintf("%s", r.z[1]+1);
    p->pMod = pMod;
    p->pParent = pParent;
    *ppOut = (Fts5Tokenizer*)p;
  }
  fr_free(&r);
  return rc;
}
static void f5tTokDelete(Fts5Tokenizer *p){
  F5tTokInst *pInst = (F5tTokInst*)p;
  if( pInst ){
    if( pInst->pParent ){
      if( pInst->pMod->parent_v2.xDelete ){
        pInst->pMod->parent_v2.xDelete(pInst->pParent);
      }else{
        pInst->pMod->parent.xDelete(pInst->pParent);
      }
    }
    sqlite3_free(pInst->zScript);
    sqlite3_free(pInst);
  }
}
/* f5tTokenizerReallyTokenize: "f5ttok tok SCRIPT FLAGS TEXT" */
static int f5tTokReally(
  F5tTokInst *pInst, void *pCtx, int flags, const char *pText, int nText,
  int (*xToken)(void*, int, const char*, int, int, int)
){
  void *pOldCtx = f5tTokCtx.pCtx;
  int (*xOld)(void*, int, const char*, int, int, int) = f5tTokCtx.xToken;
  F5tTokInst *pOldInst = f5tTokCtx.pInst;
  const char *zFlags;
  f5tTokCtx.pCtx = pCtx; f5tTokCtx.xToken = xToken; f5tTokCtx.pInst = pInst;
  switch( flags ){
    case FTS5_TOKENIZE_DOCUMENT: zFlags = "document"; break;
    case FTS5_TOKENIZE_AUX: zFlags = "aux"; break;
    case FTS5_TOKENIZE_QUERY: zFlags = "query"; break;
    case (FTS5_TOKENIZE_PREFIX | FTS5_TOKENIZE_QUERY): zFlags = "prefixquery"; break;
    default: zFlags = "invalid"; break;
  }
  Frame o = {0}, r = {0};
  fr_str(&o, "f5ttok"); fr_str(&o, "tok"); fr_str(&o, pInst->zScript);
  fr_str(&o, zFlags); fr_add(&o, pText, nText);
  send(&o); fr_free(&o);
  int rc = (serve(&r) && !strcmp(r.z[0], "ret")) ? 0 : 1;
  fr_free(&r);
  f5tTokCtx.pCtx = pOldCtx; f5tTokCtx.xToken = xOld; f5tTokCtx.pInst = pOldInst;
  return rc;
}
typedef struct { F5tTokInst *p; void *pCtx; int flags;
  int (*xToken)(void*, int, const char*, int, int, int); } F5tCbCtx;
static int f5tTokParentCb(void *pCtx, int tflags, const char *z, int n, int iStart, int iEnd){
  F5tCbCtx *p = (F5tCbCtx*)pCtx;
  (void)tflags; (void)iStart; (void)iEnd;
  return f5tTokReally(p->p, p->pCtx, p->flags, z, n, p->xToken);
}
static int f5tTokTokenize_v2(
  Fts5Tokenizer *p, void *pCtx, int flags, const char *pText, int nText,
  const char *pLoc, int nLoc, int (*xToken)(void*, int, const char*, int, int, int)
){
  F5tTokInst *pInst = (F5tTokInst*)p;
  int rc;
  pInst->pLocale = pLoc; pInst->nLocale = nLoc;
  if( pInst->pParent ){
    F5tCbCtx ctx = { pInst, pCtx, flags, xToken };
    if( pInst->pMod->parent_v2.xTokenize ){
      rc = pInst->pMod->parent_v2.xTokenize(pInst->pParent, (void*)&ctx, flags,
                                            pText, nText, pLoc, nLoc, f5tTokParentCb);
    }else{
      rc = pInst->pMod->parent.xTokenize(pInst->pParent, (void*)&ctx, flags,
                                         pText, nText, f5tTokParentCb);
    }
  }else{
    rc = f5tTokReally(pInst, pCtx, flags, pText, nText, xToken);
  }
  pInst->pLocale = 0; pInst->nLocale = 0;
  return rc;
}
static int f5tTokTokenize(
  Fts5Tokenizer *p, void *pCtx, int flags, const char *pText, int nText,
  int (*xToken)(void*, int, const char*, int, int, int)
){
  return f5tTokTokenize_v2(p, pCtx, flags, pText, nText, 0, 0, xToken);
}

/* "f5ttoken COLOCATED TOKEN START END": "ok RC" or "err MSG" */
static void f5tTokenRequest(Frame *f, Frame *o){
  if( f5tTokCtx.xToken==0 ){
    fr_str(o, "err"); fr_str(o, "sqlite3_fts5_token may only be used by tokenizer callback");
    return;
  }
  int rc = f5tTokCtx.xToken(f5tTokCtx.pCtx, atoi(f->z[1]) ? FTS5_TOKEN_COLOCATED : 0,
                            f->z[2], f->len[2], atoi(f->z[3]), atoi(f->z[4]));
  fr_str(o, "ok"); fr_int(o, rc);
}
/* "f5tlocale" */
static void f5tLocaleRequest(Frame *o){
  if( f5tTokCtx.xToken==0 ){
    fr_str(o, "err"); fr_str(o, "sqlite3_fts5_locale may only be used by tokenizer callback");
    return;
  }
  fr_str(o, "ok");
  fr_add(o, f5tTokCtx.pInst->pLocale ? f5tTokCtx.pInst->pLocale : "", f5tTokCtx.pInst->nLocale);
}

/* "f5tcreatetok DB NAME ID V2 VERSION PARENT" (PARENT "" for none):
** "ok RC" */
static void f5tCreateTokRequest(Frame *f, Frame *o){
  sqlite3 *db = getdb(f, 1);
  fts5_api *pApi = f5tApi(db, o);
  int bV2 = atoi(f->z[4]);
  if( pApi==0 ) return;
  F5tTokMod *pMod = (F5tTokMod*)sqlite3_malloc(sizeof(F5tTokMod));
  int rc = SQLITE_OK;
  memset(pMod, 0, sizeof(*pMod));
  pMod->id = atoll(f->z[3]);
  if( f->len[6] ){
    if( bV2 ){
      fts5_tokenizer_v2 *pParent = 0;
      rc = pApi->xFindTokenizer_v2(pApi, f->z[6], &pMod->pParentCtx, &pParent);
      if( rc==SQLITE_OK ){
        memcpy(&pMod->parent_v2, pParent, sizeof(fts5_tokenizer_v2));
        pMod->parent_v2.xDelete(0);
      }
    }else{
      rc = pApi->xFindTokenizer(pApi, f->z[6], &pMod->pParentCtx, &pMod->parent);
      if( rc==SQLITE_OK ) pMod->parent.xDelete(0);
    }
  }
  if( rc==SQLITE_OK ){
    if( !bV2 ){
      fts5_tokenizer t;
      t.xCreate = f5tTokCreate; t.xTokenize = f5tTokTokenize; t.xDelete = f5tTokDelete;
      rc = pApi->xCreateTokenizer(pApi, f->z[2], (void*)pMod, &t, 0);
    }else{
      fts5_tokenizer_v2 t2;
      memset(&t2, 0, sizeof(t2));
      t2.iVersion = atoi(f->z[5]);
      t2.xCreate = f5tTokCreate; t2.xTokenize = f5tTokTokenize_v2; t2.xDelete = f5tTokDelete;
      rc = pApi->xCreateTokenizer_v2(pApi, f->z[2], (void*)pMod, &t2, 0);
    }
  }
  fr_str(o, "ok"); fr_int(o, rc);
}

/* ---- origintext (f5tRegisterOriginText) ---- */
typedef struct { Fts5Tokenizer *pTok; fts5_tokenizer tokapi; } F5tOrigin;
typedef struct {
  void *pCtx; const char *pText; int nText;
  int (*xToken)(void*, int, const char*, int, int, int);
  char *aBuf; int nBuf;
} F5tOriginCb;
static int f5tOriginCreate(void *pCtx, const char **azArg, int nArg, Fts5Tokenizer **ppOut){
  fts5_api *pApi = (fts5_api*)pCtx;
  F5tOrigin *pTok = (F5tOrigin*)sqlite3_malloc64(sizeof(F5tOrigin));
  void *pTokCtx = 0;
  int rc = SQLITE_OK;
  if( nArg<1 ){
    rc = SQLITE_ERROR;
  }else{
    rc = pApi->xFindTokenizer(pApi, azArg[0], &pTokCtx, &pTok->tokapi);
  }
  if( rc==SQLITE_OK ) rc = pTok->tokapi.xCreate(pTokCtx, &azArg[1], nArg-1, &pTok->pTok);
  if( rc!=SQLITE_OK ){ sqlite3_free(pTok); pTok = 0; }
  *ppOut = (Fts5Tokenizer*)pTok;
  return rc;
}
static void f5tOriginDelete(Fts5Tokenizer *pTokenizer){
  F5tOrigin *p = (F5tOrigin*)pTokenizer;
  if( p->pTok ) p->tokapi.xDelete(p->pTok);
  sqlite3_free(p);
}
static int f5tOriginToken(void *pCtx, int tflags, const char *pToken, int nToken, int iStart, int iEnd){
  F5tOriginCb *p = (F5tOriginCb*)pCtx;
  if( nToken==(iEnd-iStart) && 0==memcmp(pToken, &p->pText[iStart], nToken) ){
    return p->xToken(p->pCtx, tflags, pToken, nToken, iStart, iEnd);
  }else{
    int nReq = nToken + 1 + (iEnd-iStart);
    if( nReq>p->nBuf ){
      sqlite3_free(p->aBuf);
      p->aBuf = sqlite3_malloc64(nReq*2);
      if( p->aBuf==0 ) return SQLITE_NOMEM;
      p->nBuf = nReq*2;
    }
    memcpy(p->aBuf, pToken, nToken);
    p->aBuf[nToken] = '\0';
    memcpy(&p->aBuf[nToken+1], &p->pText[iStart], iEnd-iStart);
    return p->xToken(p->pCtx, tflags, p->aBuf, nReq, iStart, iEnd);
  }
}
static int f5tOriginTokenize(
  Fts5Tokenizer *pTokenizer, void *pCtx, int flags, const char *pText, int nText,
  int (*xToken)(void*, int, const char*, int, int, int)
){
  F5tOrigin *p = (F5tOrigin*)pTokenizer;
  F5tOriginCb cb;
  memset(&cb, 0, sizeof(cb));
  cb.pCtx = pCtx; cb.pText = pText; cb.nText = nText; cb.xToken = xToken;
  int ret = p->tokapi.xTokenize(p->pTok, (void*)&cb, flags, pText, nText, f5tOriginToken);
  sqlite3_free(cb.aBuf);
  return ret;
}

/* f5tStrFunc: str(X), a copy of X up to its first NUL. */
static void f5tStrFunc(sqlite3_context *pCtx, int nArg, sqlite3_value **apArg){
  const char *zText = (const char*)sqlite3_value_text(apArg[0]);
  (void)nArg;
  if( zText ) sqlite3_result_text64(pCtx, zText, strlen(zText), SQLITE_TRANSIENT, SQLITE_UTF8);
}

/* "f5treg WHAT DB ?ARGS?": the registrations.  "ok RC MSG" */
static void f5tRegRequest(Frame *f, Frame *o){
  const char *zWhat = f->z[1];
  sqlite3 *db = getdb(f, 2);
  int rc = SQLITE_OK;
  if( !strcmp(zWhat, "matchinfo") ){
    rc = sqlite3Fts5TestRegisterMatchinfo(db);
  }else if( !strcmp(zWhat, "fts5tokenize") ){
    fts5_api *pApi = f5tApi(db, o);
    if( pApi==0 ) return;
    rc = sqlite3Fts5TestRegisterTok(db, pApi);
  }else if( !strcmp(zWhat, "origintext") ){
    fts5_api *pApi = f5tApi(db, o);
    if( pApi==0 ) return;
    fts5_tokenizer tok;
    tok.xCreate = f5tOriginCreate; tok.xDelete = f5tOriginDelete; tok.xTokenize = f5tOriginTokenize;
    rc = pApi->xCreateTokenizer(pApi, "origintext", (void*)pApi, &tok, 0);
  }else if( !strcmp(zWhat, "str") ){
    rc = sqlite3_create_function(db, "str", 1, SQLITE_UTF8, 0, f5tStrFunc, 0, 0);
  }else if( !strcmp(zWhat, "dropcorrupt") ){
    /* sqlite3_fts5_drop_corrupt_table DB DATABASE TABLE */
    int bDef = 0;
    rc = sqlite3_db_config(db, SQLITE_DBCONFIG_DEFENSIVE, -1, &bDef);
    if( rc==SQLITE_OK ){
      const char *zDb = f->z[3], *zTab = f->z[4];
      char *zScript = sqlite3_mprintf(
          "DELETE FROM %Q.'%q_data';"
          "DELETE FROM %Q.'%q_config';"
          "INSERT INTO %Q.'%q_data' VALUES(10, X'0000000000');"
          "INSERT INTO %Q.'%q_config' VALUES('version', 4);"
          "DROP TABLE %Q.'%q';",
          zDb, zTab, zDb, zTab, zDb, zTab, zDb, zTab, zDb, zTab
      );
      if( bDef ) sqlite3_db_config(db, SQLITE_DBCONFIG_DEFENSIVE, 0, 0);
      rc = sqlite3_exec(db, zScript, 0, 0, 0);
      if( bDef ) sqlite3_db_config(db, SQLITE_DBCONFIG_DEFENSIVE, 1, 0);
      sqlite3_free(zScript);
    }
  }
  fr_str(o, "ok"); fr_int(o, rc); fr_str(o, sqlite3_errmsg(db));
}
