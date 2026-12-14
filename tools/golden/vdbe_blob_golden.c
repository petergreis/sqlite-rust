/*
** Golden data for incremental blob I/O (Phase 5 step 4b: vdbeblob.c):
** sqlite3_blob_open, _read, _write, _reopen, _bytes and _close, with SQL
** statements that change the rows under open handles.
**
** Each scenario builds a database (UTF-8, UTF-16le or UTF-16be; page size
** 1024, so larger blobs overflow) with an attached one (page size 512),
** prints both files, then makes 500 random calls on four blob handles
** and runs random SQL.  Lines that start with "> " are results:
**
**   scenario N ENC / file main|aux HEX / extcodes 1 / fk 1 / schema ...
**   open H DB TABLE COLUMN ROW WRITE   then
**   locate ok IDB ROOT NCOL ICOL NAME | locate err MSG
**                         what sqlite3_blob_open finds in the schema
**                         (the port's Phase 6; C's own code, checked
**                         against the message C reports)
**   read H OFFSET N / write H OFFSET N SEED / reopen H ROW / close H
**   sql SQL               a statement run to the end, with its program
**                         (info/name/var/sub/ready/op) and any "reprepared"
**
** Usage: vdbe_blob_golden WORKDIR > vdbe_blob.txt
*/
#include "sqlite3.c"

static unsigned long long rngState = 0x00c0ffee12345678ULL;
static unsigned rnd(void){
  rngState ^= rngState << 13; rngState ^= rngState >> 7; rngState ^= rngState << 17;
  return (unsigned)(rngState >> 11);
}
static unsigned rndN(unsigned n){ return rnd() % n; }

static void hex(const unsigned char *a, int n){
  int i;
  if( a==0 ){ printf("N"); return; }
  if( n==0 ) printf("-");
  for(i=0; i<n; i++) printf("%02x", a[i]);
}
static void hexz(const char *z){ hex((const u8*)z, z ? (int)strlen(z) : 0); }

static u64 fnv(const unsigned char *a, i64 n){
  u64 h = 0xcbf29ce484222325ULL;
  i64 i;
  for(i=0; i<n; i++){ h ^= a[i]; h *= 0x100000001b3ULL; }
  return h;
}

static unsigned char *readFile(const char *zPath, i64 *pn){
  FILE *f = fopen(zPath, "rb");
  unsigned char *a;
  long n;
  if( f==0 ){ *pn = -1; return 0; }
  fseek(f, 0, SEEK_END); n = ftell(f); fseek(f, 0, SEEK_SET);
  a = malloc(n+1);
  if( n>0 && fread(a, 1, n, f)!=(size_t)n ){ n = 0; }
  fclose(f);
  *pn = n;
  return a;
}

/* ------------------------------------------------------------------ */
/* Which programs step 3b can run                                      */
/* ------------------------------------------------------------------ */
static const char *azNo[] = {

  "ParseSchema", "LoadAnalysis", "DropTable", "DropIndex", "DropTrigger",
  "SqlExec", "JournalMode", "Vacuum", "Checkpoint", "TypeCheck",
  "VOpen", "VFilter", "VColumn", "VNext", "VUpdate",
  "VBegin", "VCreate", "VDestroy", "VRename", "VCheck", "VInitIn",
  "IntegrityCk", 0
};
/* The test functions (registered on the connection and in the Rust
** test); built-in functions come with Phase 7. */
static const char *azFunc[] = { "half", "tag", "errf", "aux", "isum", "cat",
  "aerr", "ptrv", 0 };
static int funcOk(const FuncDef *p){
  int i;
  for(i=0; azFunc[i]; i++) if( strcmp(azFunc[i], p->zName)==0 ) return 1;
  return 0;
}
static int opOk(const Op *pOp){
  int i;
  const char *z = sqlite3OpcodeName(pOp->opcode);
  for(i=0; azNo[i]; i++) if( strcmp(azNo[i], z)==0 ) return 0;
  switch( pOp->p4type ){
    case P4_FUNCDEF: return funcOk(pOp->p4.pFunc);
    case P4_FUNCCTX: return funcOk(pOp->p4.pCtx->pFunc);
    case P4_EXPR: case P4_VTAB:
    case P4_TABLEREF:
      return 0;
  }
  return 1;
}

/* ------------------------------------------------------------------ */
/* Test functions                                                      */
/* ------------------------------------------------------------------ */
static void halfFunc(sqlite3_context *c, int n, sqlite3_value **a){
  switch( sqlite3_value_type(a[0]) ){
    case SQLITE_NULL: break;
    case SQLITE_INTEGER: case SQLITE_FLOAT:
      sqlite3_result_double(c, sqlite3_value_double(a[0])/2.0); break;
    case SQLITE_TEXT: {
      char *z = sqlite3_mprintf("%s/2", sqlite3_value_text(a[0]));
      sqlite3_result_text(c, z, -1, SQLITE_TRANSIENT);
      sqlite3_free(z);
      break;
    }
    default: sqlite3_result_error_code(c, SQLITE_MISMATCH); break;
  }
}
static void tagFunc(sqlite3_context *c, int n, sqlite3_value **a){
  const char *x = (const char*)sqlite3_value_text(a[0]);
  char *z = sqlite3_mprintf("%s:", x ? x : "null");
  const char *y = (const char*)sqlite3_value_text(a[1]);
  char *z2 = sqlite3_mprintf("%s%s", z, y ? y : "null");
  sqlite3_result_text(c, z2, -1, SQLITE_TRANSIENT);
  sqlite3_free(z); sqlite3_free(z2);
}
static void errfFunc(sqlite3_context *c, int n, sqlite3_value **a){
  sqlite3_int64 x = sqlite3_value_int64(a[0]);
  if( x==13 ) sqlite3_result_error(c, "unlucky 13", -1);
  else if( x==7 ) sqlite3_result_error_code(c, SQLITE_CONSTRAINT);
  else if( x==8 ) sqlite3_result_error_toobig(c);
  else if( x==9 ){
    /* An error code after a result: the result is the message. */
    sqlite3_result_text(c, "nine", -1, SQLITE_STATIC);
    sqlite3_result_error_code(c, SQLITE_CONSTRAINT);
  }
  else sqlite3_result_int64(c, x*x);
}
/* aux(x): "miss" the first time for this call site, then "hit N". */
static void auxDel(void *p){ sqlite3_free(p); }
static void auxFunc(sqlite3_context *c, int n, sqlite3_value **a){
  int *p = (int*)sqlite3_get_auxdata(c, 0);
  if( p ){
    char z[30];
    (*p)++;
    sqlite3_snprintf(sizeof(z), z, "hit %d", *p);
    sqlite3_result_text(c, z, -1, SQLITE_TRANSIENT);
  }else{
    p = sqlite3_malloc(sizeof(int));
    *p = 0;
    sqlite3_set_auxdata(c, 0, p, auxDel);
    sqlite3_result_text(c, "miss", -1, SQLITE_STATIC);
  }
}
typedef struct ISum { sqlite3_int64 sum; sqlite3_int64 n; } ISum;
/* isum(x, ...): the sum of the non-NULL arguments of every row. */
static void isumStep(sqlite3_context *c, int n, sqlite3_value **a){
  ISum *p = (ISum*)sqlite3_aggregate_context(c, sizeof(ISum));
  int i;
  for(i=0; i<n; i++){
    if( sqlite3_value_type(a[i])!=SQLITE_NULL ){
      p->sum += sqlite3_value_int64(a[i]);
      p->n++;
    }
  }
}
static void isumFinal(sqlite3_context *c){
  ISum *p = (ISum*)sqlite3_aggregate_context(c, 0);
  if( p && p->n ) sqlite3_result_int64(c, p->sum);
}
/* cat(x): the values as text, joined with ","; a window function. */
typedef struct Cat { char *z; int n; } Cat;
static void catStep(sqlite3_context *c, int n, sqlite3_value **a){
  Cat *p = (Cat*)sqlite3_aggregate_context(c, sizeof(Cat));
  const char *x = (const char*)sqlite3_value_text(a[0]);
  char *z = sqlite3_mprintf("%s%s%s", p->z ? p->z : "", p->z ? "," : "", x ? x : "-");
  sqlite3_free(p->z);
  p->z = z;
  p->n = (int)strlen(z);
}
static void catInverse(sqlite3_context *c, int n, sqlite3_value **a){
  Cat *p = (Cat*)sqlite3_aggregate_context(c, sizeof(Cat));
  char *e;
  if( p->z==0 ) return;
  e = strchr(p->z, ',');
  if( e==0 ){ sqlite3_free(p->z); p->z = 0; p->n = 0; return; }
  memmove(p->z, e+1, strlen(e+1)+1);
  p->n = (int)strlen(p->z);
}
static void catValue(sqlite3_context *c){
  Cat *p = (Cat*)sqlite3_aggregate_context(c, 0);
  if( p && p->z ) sqlite3_result_text(c, p->z, p->n, SQLITE_TRANSIENT);
}
static void catFinal(sqlite3_context *c){
  Cat *p = (Cat*)sqlite3_aggregate_context(c, 0);
  if( p && p->z ){
    sqlite3_result_text(c, p->z, p->n, SQLITE_TRANSIENT);
    sqlite3_free(p->z);
  }
}
/* aerr(x): fails in xStep on 13, in xFinal after exactly 5 rows. */
static void aerrStep(sqlite3_context *c, int n, sqlite3_value **a){
  sqlite3_int64 *p = (sqlite3_int64*)sqlite3_aggregate_context(c, 8);
  (*p)++;
  if( sqlite3_value_int64(a[0])==13 ) sqlite3_result_error(c, "step error", -1);
}
static void aerrFinal(sqlite3_context *c){
  sqlite3_int64 *p = (sqlite3_int64*)sqlite3_aggregate_context(c, 0);
  sqlite3_int64 n = p ? *p : 0;
  if( n==5 ) sqlite3_result_error(c, "final error", -1);
  else sqlite3_result_int64(c, n);
}
static void registerFuncs(sqlite3 *db){
  int d = SQLITE_UTF8|SQLITE_DETERMINISTIC;
  sqlite3_create_function(db, "half", 1, d, 0, halfFunc, 0, 0);
  sqlite3_create_function(db, "tag", 2, d, 0, tagFunc, 0, 0);
  sqlite3_create_function(db, "errf", 1, d, 0, errfFunc, 0, 0);
  sqlite3_create_function(db, "aux", 1, SQLITE_UTF8, 0, auxFunc, 0, 0);
  sqlite3_create_function(db, "isum", -1, d, 0, 0, isumStep, isumFinal);
  sqlite3_create_window_function(db, "cat", 1, d, 0, catStep, catFinal,
                                 catValue, catInverse, 0);
  sqlite3_create_function(db, "aerr", 1, d, 0, 0, aerrStep, aerrFinal);
}

/* Trigger programs: each is printed once, before the first program that
** calls it, as "sub ID NMEM NCSR TOKEN NOP" and its instructions.  A
** program can call itself (a trigger on the table it changes), so the
** id is given before the body is printed. */
static SubProgram *aSub[400];
static int nSub = 0;
static void *aTok[400];
static int nTok = 0;
static int subId(SubProgram *p){
  int i;
  for(i=0; i<nSub; i++) if( aSub[i]==p ) return i;
  return -1;
}
static int tokId(void *t){
  int i;
  for(i=0; i<nTok; i++) if( aTok[i]==t ) return i;
  aTok[nTok] = t;
  return nTok++;
}
/* True if the instructions, and those of every program they call, can
** be run by this step.  Each program is checked once (aSeen). */
static SubProgram *aSeen[400];
static int nSeen = 0;
static int opsOk(VdbeOp *aOp, int nOp){
  int i, j;
  for(i=0; i<nOp; i++){
    if( !opOk(&aOp[i]) ){
      printf("skip %s\n", sqlite3OpcodeName(aOp[i].opcode));
      return 0;
    }
    if( aOp[i].p4type==P4_SUBPROGRAM ){
      SubProgram *pS = aOp[i].p4.pProgram;
      for(j=0; j<nSeen && aSeen[j]!=pS; j++){}
      if( j==nSeen ){
        aSeen[nSeen++] = pS;
        if( !opsOk(pS->aOp, pS->nOp) ) return 0;
      }
    }
  }
  return 1;
}
static void printOps(VdbeOp *aOp, int nOp);
static void printSubs(VdbeOp *aOp, int nOp){
  int i;
  for(i=0; i<nOp; i++){
    if( aOp[i].p4type==P4_SUBPROGRAM ){
      SubProgram *pS = aOp[i].p4.pProgram;
      if( subId(pS)<0 ){
        aSub[nSub++] = pS;
        printSubs(pS->aOp, pS->nOp);
        printf("sub %d %d %d %d %d\n", subId(pS), pS->nMem, pS->nCsr,
               tokId(pS->token), pS->nOp);
        printOps(pS->aOp, pS->nOp);
      }
    }
  }
}

static void printMemP4(Mem *p){
  if( p->flags & MEM_Null ){ printf(" null"); }
  else if( p->flags & MEM_Int ){ printf(" int %lld", p->u.i); }
  else if( p->flags & MEM_Real ){ u64 x; memcpy(&x,&p->u.r,8); printf(" real %016llx", x); }
  else if( p->flags & MEM_Str ){ printf(" text "); hex((u8*)p->z, p->n); }
  else { printf(" blob "); hex((u8*)p->z, p->n); }
}

static int bSchemaGone = 0;
static void printOps(VdbeOp *aOps, int nOps){
  int i, j;
  for(i=0; i<nOps; i++){
    Op *pOp = &aOps[i];
    printf("op %d %d %d %d %d", pOp->opcode, pOp->p1, pOp->p2, pOp->p3, pOp->p5);
    switch( pOp->p4type ){
      case P4_NOTUSED: printf(" none"); break;
      case P4_INT32: printf(" int %d", pOp->p4.i); break;
      case P4_STATIC: case P4_DYNAMIC:
        if( pOp->opcode==OP_Blob && pOp->p4.z ){
          printf(" str "); hex((u8*)pOp->p4.z, pOp->p1);
        }else{
          printf(" str "); hexz(pOp->p4.z);
        }
        break;
      case P4_COLLSEQ: printf(" coll %s", pOp->p4.pColl->zName); break;
      case P4_KEYINFO: {
        KeyInfo *k = pOp->p4.pKeyInfo;
        printf(" keyinfo %d %d", k->nKeyField, k->nAllField - k->nKeyField);
        for(j=0; j<k->nAllField; j++){
          printf(" %s:%d", k->aColl[j] ? k->aColl[j]->zName : "-", k->aSortFlags[j]);
        }
        break;
      }
      case P4_INTARRAY: {
        u32 *a = pOp->p4.ai;
        printf(" intarray %u", a[0]);
        for(j=1; j<=(int)a[0]; j++) printf(" %u", a[j]);
        break;
      }
      case P4_MEM: printf(" mem"); printMemP4(pOp->p4.pMem); break;
      /* (After a schema reset these objects are gone: only their names
      ** are shown by EXPLAIN, and the program is not listed then.) */
      case P4_TABLE:
        if( bSchemaGone ) printf(" table ? 1");
        else printf(" table %s %d", pOp->p4.pTab->zName, HasRowid(pOp->p4.pTab));
        break;
      case P4_INDEX:
        if( bSchemaGone ) printf(" index ?");
        else printf(" index %s", pOp->p4.pIdx->zName);
        break;
      case P4_SUBRTNSIG: printf(" sig %d ", pOp->p4.pSubrtnSig->selId);
        hexz(pOp->p4.pSubrtnSig->zAff); break;
      case P4_SUBPROGRAM: printf(" program %d", subId(pOp->p4.pProgram)); break;
      case P4_FUNCDEF: printf(" funcdef %s %d", pOp->p4.pFunc->zName, pOp->p4.pFunc->nArg); break;
      case P4_FUNCCTX: printf(" funcctx %s %d %d %d", pOp->p4.pCtx->pFunc->zName,
                              pOp->p4.pCtx->pFunc->nArg, pOp->p4.pCtx->argc,
                              pOp->p4.pCtx->iOp); break;
      default: printf(" unknown %d", pOp->p4type); break;
    }
    printf("\n");
  }
}

/* ptrv(x): the integer behind a pointer of type "pv" bound to x, or NULL. */
static void ptrvFunc(sqlite3_context *c, int n, sqlite3_value **a){
  sqlite3_int64 *p = (sqlite3_int64*)sqlite3_value_pointer(a[0], "pv");
  if( p ) sqlite3_result_int64(c, *p);
}

/* ------------------------------------------------------------------ */
/* Programs                                                            */
/* ------------------------------------------------------------------ */
/* Print what the compiler recorded on statement p and its program:
**   info EXPLAIN NRESCOL NRESALLOC EXPMASK SMIMASK HAVEEQP READONLY READER
**   name I HEX         aColName[I] (only those set)
**   var N HEX          a named parameter
**   (sub ...) ready ... op ...
*/
static void printProgram(sqlite3_stmt *pStmt){
  Vdbe *v = (Vdbe*)pStmt;
  int nMem, i;
  nSeen = 0;
  if( !opsOk(v->aOp, v->nOp) ){
    fprintf(stderr, "cannot run: %s\n", v->zSql);
    exit(1);
  }
  nSub = 0;
  printSubs(v->aOp, v->nOp);
  printf("info %d %d %d %u %u %d %d %d\n", v->explain, v->nResColumn,
         v->nResAlloc, v->expmask, v->smimask, v->haveEqpOps, v->readOnly,
         v->bIsReader);
  for(i=0; i<v->nResAlloc*COLNAME_N; i++){
    Mem *m = &v->aColName[i];
    if( m->flags & MEM_Str ){ printf("name %d ", i); hex((u8*)m->z, m->n); printf("\n"); }
  }
  if( v->pVList ){
    VList *a = v->pVList;
    int mx = a[1];
    for(i=2; i<mx; i+=a[i+1]){ printf("var %d ", a[i]); hexz((char*)&a[i+2]); printf("\n"); }
  }
  nMem = v->nMem - v->nCursor - ((v->nCursor==0 && v->nMem>0) ? 1 : 0);
  printf("ready %d %d %d %d %d %d\n", nMem, v->nCursor, v->nVar, v->nOp,
         v->changeCntOn, v->usesStmtJournal);
  printOps(v->aOp, v->nOp);
}

/* ------------------------------------------------------------------ */
/* Output                                                              */
/* ------------------------------------------------------------------ */
static void printErr(sqlite3 *db){
  printf("> err %d %d %d ", sqlite3_errcode(db), sqlite3_extended_errcode(db),
         sqlite3_error_offset(db));
  hexz(sqlite3_errmsg(db));
  printf("\n");
}
static void pdbl(double r){ u64 x; memcpy(&x, &r, 8); printf(" %016llx", x); }

/* ------------------------------------------------------------------ */
/* Blob handles                                                        */
/* ------------------------------------------------------------------ */
#define NH 4
static sqlite3_blob *apBlob[NH];
static sqlite3_stmt *pCur;     /* the SQL statement running, if any */
static int nCurRep;

/* sqlite3_step may prepare the SQL statement again: print each program. */
static void checkReprepare(void){
  int n;
  if( pCur==0 ) return;
  n = sqlite3_stmt_status(pCur, SQLITE_STMTSTATUS_REPREPARE, 0);
  if( n!=nCurRep ){
    if( n!=nCurRep+1 ){ fprintf(stderr, "prepared %d times\n", n-nCurRep); exit(1); }
    printf("reprepared\n");
    bSchemaGone = !DbHasProperty(sqlite3_db_handle(pCur), 0, DB_SchemaLoaded);
    printProgram(pCur);
    bSchemaGone = 0;
    nCurRep = n;
  }
}
static int profileCb(unsigned m, void *ctx, void *pStmt, void *x){
  if( pStmt==pCur ) checkReprepare();
  return 0;
}

/* What sqlite3_blob_open finds out from the schema before it builds its
** program (the name lookup and the checks; Phase 6 in the port).  This is
** C's own code, so it is checked against the message C reports. */
static int locate(sqlite3 *db, const char *zDb, const char *zTable,
                  const char *zColumn, int wrFlag, char **pzErr,
                  int *piDb, int *piCol, Table **ppTab){
  Parse sParse;
  Table *pTab;
  int iCol;
  *pzErr = 0;
  sqlite3ParseObjectInit(&sParse, db);
  sqlite3BtreeEnterAll(db);
  pTab = sqlite3LocateTable(&sParse, 0, zTable, zDb);
  if( pTab && IsVirtual(pTab) ){
    pTab = 0;
    sqlite3ErrorMsg(&sParse, "cannot open virtual table: %s", zTable);
  }
  if( pTab && !HasRowid(pTab) ){
    pTab = 0;
    sqlite3ErrorMsg(&sParse, "cannot open table without rowid: %s", zTable);
  }
  if( pTab && (pTab->tabFlags&TF_HasGenerated)!=0 ){
    pTab = 0;
    sqlite3ErrorMsg(&sParse, "cannot open table with generated columns: %s", zTable);
  }
  if( pTab && IsView(pTab) ){
    pTab = 0;
    sqlite3ErrorMsg(&sParse, "cannot open view: %s", zTable);
  }
  sqlite3BtreeLeaveAll(db);
  if( pTab==0 ){
    *pzErr = sParse.zErrMsg; sParse.zErrMsg = 0;
    sqlite3ParseObjectReset(&sParse);
    return 1;
  }
  sqlite3ParseObjectReset(&sParse);
  *piDb = sqlite3SchemaToIndex(db, pTab->pSchema);
  iCol = sqlite3ColumnIndex(pTab, zColumn);
  if( iCol<0 ){
    *pzErr = sqlite3MPrintf(db, "no such column: \"%s\"", zColumn);
    return 1;
  }
  if( wrFlag ){
    const char *zFault = 0;
    Index *pIdx;
    if( db->flags&SQLITE_ForeignKeys ){
      FKey *pFKey;
      for(pFKey=pTab->u.tab.pFKey; pFKey; pFKey=pFKey->pNextFrom){
        int j;
        for(j=0; j<pFKey->nCol; j++){
          if( pFKey->aCol[j].iFrom==iCol ) zFault = "foreign key";
        }
      }
    }
    for(pIdx=pTab->pIndex; pIdx; pIdx=pIdx->pNext){
      int j;
      for(j=0; j<pIdx->nKeyCol; j++){
        if( pIdx->aiColumn[j]==iCol || pIdx->aiColumn[j]==XN_EXPR ) zFault = "indexed";
      }
    }
    if( zFault ){
      *pzErr = sqlite3MPrintf(db, "cannot open %s column for writing", zFault);
      return 1;
    }
  }
  *piCol = iCol;
  *ppTab = pTab;
  return 0;
}

static const char *azTab[] = { "t1", "t2", "t3", "t4", "v1", "t5", "t6", "nosuch", "T1" };
static const char *azCol[] = { "a", "b", "c", "d", "e", "x", "y", "p", "q", "k",
                               "v", "z", "w", "m", "n", "B", "nosuch" };
static const char *azDb[] = { 0, "main", "aux", "temp" };
#define N(a) (int)(sizeof(a)/sizeof(a[0]))

static void doOpen(sqlite3 *db, int h){
  const char *zTab = azTab[rndN(N(azTab))];
  const char *zCol = azCol[rndN(N(azCol))];
  const char *zDb = azDb[rndN(N(azDb))];
  i64 iRow = (i64)rndN(40) - 2;
  int wr = rndN(2), rc, iDb = 0, iCol = 0;
  char *zErr = 0;
  Table *pTab = 0;
  /* Mostly a table and column that exist. */
  if( rndN(3) ){ zTab = rndN(4) ? "t1" : "t5"; zDb = 0; }
  if( rndN(3) && strcmp(zTab, "t1")==0 ) zCol = rndN(3) ? "b" : "c";
  if( rndN(3) && strcmp(zTab, "t5")==0 ) zCol = "z";
  printf("open %d ", h); hexz(zDb); printf(" "); hexz(zTab); printf(" ");
  hexz(zCol); printf(" %lld %d\n", iRow, wr);
  if( locate(db, zDb, zTab, zCol, wr, &zErr, &iDb, &iCol, &pTab) ){
    printf("locate err "); hexz(zErr); printf("\n");
  }else{
    printf("locate ok %d %d %d %d ", iDb, pTab->tnum, pTab->nCol, iCol);
    hexz(pTab->zName); printf("\n");
  }
  rc = sqlite3_blob_open(db, zDb, zTab, zCol, iRow, wr, &apBlob[h]);
  if( zErr ){
    if( rc!=SQLITE_ERROR || strcmp(zErr, sqlite3_errmsg(db)) ){
      fprintf(stderr, "locate: %s / %s\n", zErr, sqlite3_errmsg(db)); exit(1);
    }
    sqlite3DbFree(db, zErr);
  }
  printf("> rc %d %d\n", rc, sqlite3_blob_bytes(apBlob[h]));
  printErr(db);
}

static void doRead(sqlite3 *db, int h){
  static unsigned char a[5000];
  int nb = sqlite3_blob_bytes(apBlob[h]);
  int off = rndN(8)==0 ? (int)rndN(20) - 5 : (nb ? (int)rndN(nb+1) : 0);
  int n = rndN(8)==0 ? (int)rndN(50) - 3 : (int)rndN(nb - off + 2 > 0 ? nb - off + 2 : 2);
  int rc;
  if( rndN(4)==0 && off<nb ) n = nb - off;   /* to the end */
  if( n>(int)sizeof(a) ) n = sizeof(a);
  printf("read %d %d %d\n", h, off, n);
  memset(a, 0x5a, sizeof(a));
  rc = sqlite3_blob_read(apBlob[h], a, n, off);
  printf("> rc %d", rc);
  if( rc==SQLITE_OK ){
    if( n<=32 ){ printf(" "); hex(a, n); }
    else printf(" %d %016llx", n, fnv(a, n));
  }
  printf("\n");
  printErr(db);
}

static void doWrite(sqlite3 *db, int h){
  static unsigned char a[5000];
  int nb = sqlite3_blob_bytes(apBlob[h]);
  int off = rndN(8)==0 ? (int)rndN(20) - 5 : (nb ? (int)rndN(nb+1) : 0);
  int n = rndN(8)==0 ? (int)rndN(50) - 3 : (int)rndN(nb - off + 2 > 0 ? nb - off + 2 : 2);
  int seed = rndN(256), i, rc;
  if( n>(int)sizeof(a) ) n = sizeof(a);
  for(i=0; i<(n>0?n:0); i++) a[i] = (unsigned char)(seed + i*7);
  printf("write %d %d %d %d\n", h, off, n, seed);
  rc = sqlite3_blob_write(apBlob[h], a, n, off);
  printf("> rc %d\n", rc);
  printErr(db);
}

/* Run one SQL statement to the end. */
static void doSql(sqlite3 *db, const char *zSql){
  int rc, nRow = 0;
  u64 h = 0;
  printf("sql "); hexz(zSql); printf("\n");
  rc = sqlite3_prepare_v2(db, zSql, -1, &pCur, 0);
  if( rc ){ fprintf(stderr, "%s: %s\n", zSql, sqlite3_errmsg(db)); exit(1); }
  nCurRep = 0;
  printProgram(pCur);
  while( (rc = sqlite3_step(pCur))==SQLITE_ROW ){
    int c;
    checkReprepare();
    for(c=0; c<sqlite3_column_count(pCur); c++){
      const unsigned char *z = sqlite3_column_blob(pCur, c);
      int n = sqlite3_column_bytes(pCur, c);
      h = h*31 + fnv(z, z ? n : 0) + sqlite3_column_type(pCur, c);
    }
    nRow++;
  }
  checkReprepare();
  printf("> step %d %d %016llx\n", rc, nRow, h);
  printErr(db);
  rc = sqlite3_finalize(pCur);
  pCur = 0;
  printf("> rc %d\n", rc);
  printErr(db);
}

static void randomSql(sqlite3 *db){
  char z[8000];
  int a = rndN(34), k = rndN(12), i, n;
  switch( k ){
    case 0: case 1: {
      n = rndN(5)==0 ? 1000 + rndN(2500) : rndN(60);
      sqlite3_snprintf(sizeof(z), z, "UPDATE t1 SET b = x'");
      i = (int)strlen(z);
      for(; n>0; n--){ sqlite3_snprintf(sizeof(z)-i, z+i, "%02x", (n*13+a)&0xff); i += 2; }
      sqlite3_snprintf(sizeof(z)-i, z+i, "' WHERE a = %d", a);
      break;
    }
    case 2: sqlite3_snprintf(sizeof(z), z, "UPDATE t1 SET d = %d WHERE a = %d", k, a); break;
    case 3: sqlite3_snprintf(sizeof(z), z, "DELETE FROM t1 WHERE a = %d", a); break;
    case 4: sqlite3_snprintf(sizeof(z), z,
              "INSERT OR REPLACE INTO t1(a, b, c, d, e) VALUES(%d, x'0102030405', 'row%d', %d.5, %d)",
              a, a, a, a%3); break;
    case 5: sqlite3_snprintf(sizeof(z), z, "SELECT a, b, c, d FROM t1 WHERE a >= %d", a); break;
    case 6: sqlite3_snprintf(sizeof(z), z, "SELECT z, w FROM t5 ORDER BY rowid"); break;
    case 7: sqlite3_snprintf(sizeof(z), z, "UPDATE t5 SET w = w + 1 WHERE rowid = %d", a%12); break;
    case 8: sqlite3_snprintf(sizeof(z), z, "BEGIN"); break;
    case 9: sqlite3_snprintf(sizeof(z), z, "COMMIT"); break;
    case 10: sqlite3_snprintf(sizeof(z), z, "UPDATE t1 SET c = 'changed%d' WHERE a = %d", k, a); break;
    default: sqlite3_snprintf(sizeof(z), z, "DELETE FROM t5 WHERE rowid = %d", a%12); break;
  }
  doSql(db, z);
}

static void scenario(const char *zDir, int iScen){
  static const char *azEnc[] = { "UTF-8", "UTF-16le", "UTF-16be" };
  char zMain[512], zAux[512], zSql[8000];
  sqlite3 *db;
  int i, h;

  sqlite3_snprintf(sizeof(zMain), zMain, "%s/main.db", zDir);
  sqlite3_snprintf(sizeof(zAux), zAux, "%s/auxdb.db", zDir);
  unlink(zMain); unlink(zAux);
  sqlite3_open(zMain, &db);
  sqlite3_snprintf(sizeof(zSql), zSql, "PRAGMA encoding='%s'; PRAGMA page_size=1024;"
                   "ATTACH '%q' AS aux; PRAGMA aux.page_size=512;", azEnc[iScen%3], zAux);
  sqlite3_exec(db, zSql, 0, 0, 0);
  sqlite3_exec(db,
    "CREATE TABLE t1(a INTEGER PRIMARY KEY, b BLOB, c TEXT, d, e INT);"
    "CREATE INDEX t1e ON t1(e);"
    "CREATE TABLE t2(x, y REFERENCES t1(a));"
    "CREATE INDEX t2x ON t2(x);"
    "CREATE TABLE t6(m, n);"
    "CREATE INDEX t6n ON t6(n+1);"
    "INSERT INTO t6 VALUES(x'010203', 1), ('text', 2);"
    "CREATE TABLE t3(p, q AS (p || 'x'));"
    "CREATE TABLE t4(k PRIMARY KEY, v) WITHOUT ROWID;"
    "CREATE VIEW v1 AS SELECT a, b FROM t1;"
    "CREATE TABLE aux.t5(z BLOB, w);", 0, 0, 0);
  for(i=1; i<=30; i++){
    int n = (i%7==0) ? 1500 + i*40 : i*3, j, k;
    sqlite3_snprintf(sizeof(zSql), zSql, "INSERT INTO t1 VALUES(%d, x'", i);
    k = (int)strlen(zSql);
    for(j=0; j<n; j++){ sqlite3_snprintf(sizeof(zSql)-k, zSql+k, "%02x", (i*j+5)&0xff); k += 2; }
    sqlite3_snprintf(sizeof(zSql)-k, zSql+k, "', '%s%d', %s, %d)",
        i%5==0 ? "" : "text", i, i%4==0 ? "NULL" : i%4==1 ? "1.5" : "42", i%3);
    sqlite3_exec(db, zSql, 0, 0, 0);
    if( i%3==0 ){
      sqlite3_snprintf(sizeof(zSql), zSql,
        "INSERT INTO t5 VALUES(x'%02x%02x%02x', %d); INSERT INTO t2 VALUES(%d, %d);",
        i, i+1, i+2, i, i, i);
      sqlite3_exec(db, zSql, 0, 0, 0);
    }
  }
  /* A row whose b is NULL, one where it is an integer, one a real. */
  sqlite3_exec(db, "INSERT INTO t1 VALUES(31, NULL, 'n', 1, 0);"
                   "INSERT INTO t1 VALUES(32, 17, 'i', 1, 0);"
                   "INSERT INTO t1 VALUES(33, 2.5, 'r', 1, 0);", 0, 0, 0);
  sqlite3_close(db);

  printf("scenario %d %d\n", iScen, iScen%3 + 1);
  {
    i64 n; unsigned char *a = readFile(zMain, &n);
    printf("file main "); hex(a, (int)n); printf("\n");
    free(a);
    a = readFile(zAux, &n);
    printf("file aux "); hex(a, (int)n); printf("\n");
    free(a);
  }
  sqlite3_open(zMain, &db);
  registerFuncs(db);
  sqlite3_snprintf(sizeof(zSql), zSql, "ATTACH '%q' AS aux", zAux);
  sqlite3_exec(db, zSql, 0, 0, 0);
  sqlite3_trace_v2(db, SQLITE_TRACE_PROFILE, profileCb, 0);
  if( iScen>=3 ){
    sqlite3_extended_result_codes(db, 1);
    printf("extcodes 1\n");
  }
  if( iScen%2 ){
    sqlite3_exec(db, "PRAGMA foreign_keys=ON", 0, 0, 0);
    printf("fk 1\n");
  }
  sqlite3_exec(db, "SELECT 1 FROM t1, t5 LIMIT 0", 0, 0, 0);
  printf("schema %d %d %d %d\n", db->aDb[0].pSchema->schema_cookie,
         db->aDb[0].pSchema->iGeneration, db->aDb[2].pSchema->schema_cookie,
         db->aDb[2].pSchema->iGeneration);
  for(h=0; h<NH; h++) apBlob[h] = 0;
  for(i=0; i<500; i++){
    int x = rndN(100);
    h = rndN(NH);
    if( apBlob[h]==0 && x<70 ){
      doOpen(db, h);
    }else if( x<30 ){
      doRead(db, h);
    }else if( x<50 ){
      doWrite(db, h);
    }else if( x<56 ){
      i64 iRow = (i64)rndN(40) - 2;
      int rc;
      printf("reopen %d %lld\n", h, iRow);
      rc = sqlite3_blob_reopen(apBlob[h], iRow);
      printf("> rc %d %d\n", rc, sqlite3_blob_bytes(apBlob[h]));
      printErr(db);
    }else if( x<64 ){
      int rc;
      printf("close %d\n", h);
      rc = sqlite3_blob_close(apBlob[h]);
      apBlob[h] = 0;
      printf("> rc %d\n", rc);
      printErr(db);
    }else{
      randomSql(db);
    }
  }
  for(h=0; h<NH; h++){
    if( apBlob[h] ){
      printf("close %d\n", h);
      printf("> rc %d\n", sqlite3_blob_close(apBlob[h]));
      printErr(db);
    }
  }
  /* What the blob writes left in the files. */
  doSql(db, "SELECT a, b, c, d, e FROM t1 ORDER BY a");
  doSql(db, "SELECT rowid, z, w FROM t5 ORDER BY rowid");
  sqlite3_close(db);
}

int main(int argc, char **argv){
  int i;
  if( argc!=2 ){ fprintf(stderr, "usage: %s WORKDIR\n", argv[0]); return 1; }
  for(i=0; i<6; i++) scenario(argv[1], i);
  return 0;
}
