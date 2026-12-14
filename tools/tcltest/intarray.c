/* The "intarray" virtual table of testfixture (src/test_intarray.c, public
** domain): a table over an array of integers the test binds.  Included by
** server.c; crates/tcltest/src/intarray.rs is the port's twin.
**
**   intarraycreate DB NAME   the array's handle (0 on error), and rc
**   intarraybind H VALUE...
*/
typedef struct sqlite3_intarray sqlite3_intarray;
struct sqlite3_intarray {
  int n;
  sqlite3_int64 *a;
  void (*xFree)(void*);
};
typedef struct intarray_vtab intarray_vtab;
typedef struct intarray_cursor intarray_cursor;
struct intarray_vtab {
  sqlite3_vtab base;
  sqlite3_intarray *pContent;
};
struct intarray_cursor {
  sqlite3_vtab_cursor base;
  int i;
};
static void intarrayFree(void *pX){
  sqlite3_intarray *p = (sqlite3_intarray*)pX;
  if( p->xFree ) p->xFree(p->a);
  sqlite3_free(p);
}
static int intarrayDestroy(sqlite3_vtab *p){
  sqlite3_free(p);
  return 0;
}
static int intarrayCreate(sqlite3 *db, void *pAux, int argc, const char *const*argv,
                          sqlite3_vtab **ppVtab, char **pzErr){
  int rc = SQLITE_NOMEM;
  intarray_vtab *pVtab = sqlite3_malloc64(sizeof(intarray_vtab));
  (void)argc; (void)argv; (void)pzErr;
  if( pVtab ){
    memset(pVtab, 0, sizeof(intarray_vtab));
    pVtab->pContent = (sqlite3_intarray*)pAux;
    rc = sqlite3_declare_vtab(db, "CREATE TABLE x(value INTEGER PRIMARY KEY)");
  }
  *ppVtab = (sqlite3_vtab *)pVtab;
  return rc;
}
static int intarrayOpen(sqlite3_vtab *pVTab, sqlite3_vtab_cursor **ppCursor){
  intarray_cursor *pCur = sqlite3_malloc64(sizeof(intarray_cursor));
  (void)pVTab;
  if( pCur==0 ) return SQLITE_NOMEM;
  memset(pCur, 0, sizeof(intarray_cursor));
  *ppCursor = (sqlite3_vtab_cursor *)pCur;
  return SQLITE_OK;
}
static int intarrayClose(sqlite3_vtab_cursor *cur){
  sqlite3_free(cur);
  return SQLITE_OK;
}
static int intarrayColumn(sqlite3_vtab_cursor *cur, sqlite3_context *ctx, int i){
  intarray_cursor *pCur = (intarray_cursor*)cur;
  intarray_vtab *pVtab = (intarray_vtab*)cur->pVtab;
  (void)i;
  if( pCur->i>=0 && pCur->i<pVtab->pContent->n ){
    sqlite3_result_int64(ctx, pVtab->pContent->a[pCur->i]);
  }
  return SQLITE_OK;
}
static int intarrayRowid(sqlite3_vtab_cursor *cur, sqlite_int64 *pRowid){
  *pRowid = ((intarray_cursor *)cur)->i;
  return SQLITE_OK;
}
static int intarrayEof(sqlite3_vtab_cursor *cur){
  intarray_cursor *pCur = (intarray_cursor *)cur;
  intarray_vtab *pVtab = (intarray_vtab *)cur->pVtab;
  return pCur->i>=pVtab->pContent->n;
}
static int intarrayNext(sqlite3_vtab_cursor *cur){
  ((intarray_cursor *)cur)->i++;
  return SQLITE_OK;
}
static int intarrayFilter(sqlite3_vtab_cursor *pVtabCursor, int idxNum,
                          const char *idxStr, int argc, sqlite3_value **argv){
  (void)idxNum; (void)idxStr; (void)argc; (void)argv;
  ((intarray_cursor *)pVtabCursor)->i = 0;
  return SQLITE_OK;
}
static int intarrayBestIndex(sqlite3_vtab *tab, sqlite3_index_info *pIdxInfo){
  (void)tab; (void)pIdxInfo;
  return SQLITE_OK;
}
static sqlite3_module intarrayModule = {
  0, intarrayCreate, intarrayCreate, intarrayBestIndex, intarrayDestroy,
  intarrayDestroy, intarrayOpen, intarrayClose, intarrayFilter, intarrayNext,
  intarrayEof, intarrayColumn, intarrayRowid, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
  0, 0
};

static sqlite3_intarray *aIntarray[MAXH];
static int nIntarray = 1;

/* sqlite3_intarray_create */
static int intarrayRequest(const char *c, Frame *f, Frame *o){
  if(!strcmp(c,"intarraycreate")){
    sqlite3 *db = getdb(f,1);
    sqlite3_intarray *p = sqlite3_malloc64(sizeof(*p));
    int rc, h = 0;
    memset(p, 0, sizeof(*p));
    rc = sqlite3_create_module_v2(db, f->z[2], &intarrayModule, p,
                                  (void(*)(void*))intarrayFree);
    if( rc==SQLITE_OK ){
      char *zSql = sqlite3_mprintf("CREATE VIRTUAL TABLE temp.%Q USING %Q", f->z[2], f->z[2]);
      rc = sqlite3_exec(db, zSql, 0, 0, 0);
      sqlite3_free(zSql);
    }
    if( rc==SQLITE_OK && nIntarray<MAXH ){ h = nIntarray++; aIntarray[h] = p; }
    fr_str(o,"ok"); fr_int(o,h); fr_int(o,rc);
  }else if(!strcmp(c,"intarraybind")){
    int h = atoi(f->z[1]), n = f->n - 2, i;
    sqlite3_intarray *p = (h>0 && h<MAXH) ? aIntarray[h] : 0;
    sqlite3_int64 *a = sqlite3_malloc64(sizeof(a[0])*(n>0 ? n : 1));
    for(i=0; i<n; i++) a[i] = atoll(f->z[i+2]);
    if( p ){
      if( p->xFree ) p->xFree(p->a);
      p->n = n; p->a = a; p->xFree = sqlite3_free;
    }else{
      sqlite3_free(a);
    }
    fr_str(o,"ok");
  }else{
    return 0;
  }
  return 1;
}
