/*
** Golden data for the prepared-statement interface (Phase 5 step 4a:
** vdbeapi.c): sqlite3_step with its automatic re-prepare, reset,
** finalize, the bind and column families, column and parameter names,
** sqlite3_stmt_explain, sqlite3_stmt_status, expiry, and the
** connection's error state (errcode, extended codes, errmsg, errmsg16).
**
** Each scenario builds a small database (UTF-8, UTF-16le or UTF-16be),
** prints the file, then makes 700 random calls on six statement slots.
** Lines that start with "> " are results; the others are the calls (and
** the programs the compiler made):
**
**   scenario N ENC / file HEX / limit N / schema COOKIE GEN
**   prepare S VARIANT SQL   prepare (0), _v2 (1) or _v3 PERSISTENT (2)
**   info / name / var / sub / ready / op   the program (see printProgram)
**   reprepared S            sqlite3_step or sqlite3_stmt_explain prepared
**                           the statement again: the new program follows
**   bind S J KIND VALUE / step S / get S RECIPES / reset S / clear S
**   finalize S / names S / about S / status S OP RESET / explain S MODE
**   expire CODE / transfer S T / extcodes ON / errmsg16 / interrupt
**
** The Rust test makes the same calls on the port's statements (built from
** the printed programs) and must print the same results.
**
** Usage: vdbe_api_golden WORKDIR > vdbe_api.txt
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
/* Statements                                                          */
/* ------------------------------------------------------------------ */
static const char *azTmpl[] = {
  "SELECT a, b AS bee, c, d, e FROM t1 WHERE a > :lo ORDER BY a",
  "SELECT b, half(c), isum(a, e) FROM t1 WHERE e = @e GROUP BY b",
  "SELECT * FROM t1 WHERE a = ?1 OR b = ?2",
  "SELECT b, a FROM t1 ORDER BY a LIMIT ?1",
  "SELECT x, y FROM t2 WHERE y = ?1",
  "INSERT INTO t1(a,b,c,d,e) VALUES(?1,?2,?3,?4,?5)",
  "UPDATE t1 SET c = ?2 WHERE a = ?1",
  "DELETE FROM t1 WHERE a = $a",
  "SELECT ?1, ?2, ?3 || ?4, $x, :y, @z, ?7, ?1 + ?2",
  "SELECT errf(?1)",
  "SELECT ptrv(?1), ?1 IS NULL",
  "EXPLAIN SELECT a FROM t1 WHERE b = ?1",
  "EXPLAIN QUERY PLAN SELECT * FROM t1, t2 WHERE b = x AND c > ?1",
  "BEGIN",
  "COMMIT",
  "ROLLBACK",
  "SELECT a FROM t1 WHERE a = ?1 LIMIT ?40",
  "INSERT INTO t2 VALUES(?1, ?2) RETURNING rowid, x, y",
  "SELECT a, b FROM t1 WHERE c > ?1 AND c < ?2",
  "SELECT d FROM t1 WHERE a = ?1",
  "",   /* PRAGMA schema_version = cookie + 1 */
  "SELECT x FROM t2 ORDER BY y DESC, x",
  "SAVEPOINT sp",
  "RELEASE sp",
};
#define NTMPL (int)(sizeof(azTmpl)/sizeof(azTmpl[0]))
#define K_BUMP 20

#define NSLOT 6
static sqlite3_stmt *apSlot[NSLOT];
static int aRep[NSLOT];       /* the REPREPARE count last seen */

static const char *azWord[] = { "a", "b", "c", "apple", "Apple", "banana",
  "cherry", "x", "zz", "m", "mango", "", "q", "kiwi", "lemon", "Z",
  "\xc3\xa9t\xc3\xa9", "\xe2\x82\xac" };
#define NWORD (int)(sizeof(azWord)/sizeof(azWord[0]))

/* After a call that can prepare the statement again (step, explain):
** print the new program. */
static void checkReprepare(int s){
  int n = sqlite3_stmt_status(apSlot[s], SQLITE_STMTSTATUS_REPREPARE, 0);
  if( n!=aRep[s] ){
    if( n!=aRep[s]+1 ){ fprintf(stderr, "prepared %d times\n", n-aRep[s]); exit(1); }
    sqlite3 *db = sqlite3_db_handle(apSlot[s]);
    printf("reprepared %d\n", s);
    bSchemaGone = !DbHasProperty(db, 0, DB_SchemaLoaded);
    printProgram(apSlot[s]);
    bSchemaGone = 0;
    aRep[s] = n;
  }
}

/* sqlite3_step can prepare a statement more than once (a new program can
** expire as it runs); each program ends its run with this callback
** before the next is made, so print it here. */
static int profileCb(unsigned m, void *ctx, void *pStmt, void *x){
  int s;
  for(s=0; s<NSLOT && apSlot[s]!=pStmt; s++){}
  if( s<NSLOT ) checkReprepare(s);
  return 0;
}

static void doPrepare(sqlite3 *db, int s){
  int k = rndN(NTMPL), var = rndN(3), rc;
  char zBuf[100];
  const char *zSql = azTmpl[k];
  if( k==K_BUMP ){
    sqlite3_snprintf(sizeof(zBuf), zBuf, "PRAGMA schema_version = %d",
                     db->aDb[0].pSchema->schema_cookie + 1);
    zSql = zBuf;
  }
  printf("prepare %d %d ", s, var); hexz(zSql); printf("\n");
  if( var==0 ) rc = sqlite3_prepare(db, zSql, -1, &apSlot[s], 0);
  else if( var==1 ) rc = sqlite3_prepare_v2(db, zSql, -1, &apSlot[s], 0);
  else rc = sqlite3_prepare_v3(db, zSql, -1, SQLITE_PREPARE_PERSISTENT, &apSlot[s], 0);
  if( rc ){
    /* Only an interrupt (while other statements run) stops it. */
    if( rc!=SQLITE_INTERRUPT ){ fprintf(stderr, "prepare: %s\n", sqlite3_errmsg(db)); exit(1); }
    printf("> fail %d\n", rc);
    printErr(db);
    return;
  }
  printProgram(apSlot[s]);
  aRep[s] = 0;
  printErr(db);
}

/* UTF-16 in the given byte order (1 big-endian), optionally with a BOM. */
static int utf16(const char *z, unsigned char *a, int be, int bom){
  int n = 0, i;
  if( bom ){ a[n++] = be ? 0xfe : 0xff; a[n++] = be ? 0xff : 0xfe; }
  for(i=0; z[i]; i++){
    unsigned c = (unsigned char)z[i];
    if( c>=0xc0 ){
      /* two- and three-byte sequences of the words above */
      if( c<0xe0 ){ c = ((c&0x1f)<<6) | (z[i+1]&0x3f); i += 1; }
      else{ c = ((c&0x0f)<<12) | ((z[i+1]&0x3f)<<6) | (z[i+2]&0x3f); i += 2; }
    }
    a[n++] = be ? (c>>8) : (c&0xff);
    a[n++] = be ? (c&0xff) : (c>>8);
  }
  return n;
}

static void doBind(sqlite3 *db, int s){
  sqlite3_stmt *p = apSlot[s];
  int nVar = sqlite3_bind_parameter_count(p);
  int j, rc = 0, kind = rndN(16);
  static unsigned char a[6000];
  /* Mostly a valid parameter; sometimes by name, 0 or one too many. */
  j = rndN(10)==0 ? (int)rndN(2)*(nVar+1) : 1 + (int)rndN(nVar>0 ? nVar : 1);
  if( rndN(4)==0 && j>=1 && j<=nVar ){
    const char *zName = sqlite3_bind_parameter_name(p, j);
    if( zName ) j = sqlite3_bind_parameter_index(p, zName);
  }
  /* (bind_value prepares a statement, which fails when interrupted.) */
  if( kind==15 && sqlite3_is_interrupted(db) ) kind = 11;
  printf("bind %d %d", s, j);
  switch( kind ){
    case 0: case 1: {
      i64 x = (i64)rndN(8) - 2;
      printf(" int %lld\n", x); rc = sqlite3_bind_int64(p, j, x); break;
    }
    case 2: {
      i64 x = (i64)rndN(300) - 20;
      printf(" int %lld\n", x); rc = sqlite3_bind_int64(p, j, x); break;
    }
    case 3: {
      int x = (int)rndN(100) - 3;
      printf(" int32 %d\n", x); rc = sqlite3_bind_int(p, j, x); break;
    }
    case 4: {
      double r = (double)((int)rndN(400) - 100) / 4.0;
      printf(" double"); pdbl(r); printf("\n"); rc = sqlite3_bind_double(p, j, r); break;
    }
    case 5: case 6: {
      const char *z = azWord[rndN(NWORD)];
      printf(" text "); hexz(z); printf("\n");
      rc = sqlite3_bind_text(p, j, z, -1, SQLITE_TRANSIENT); break;
    }
    case 7: {
      int bom = rndN(3), n;
      n = utf16(azWord[rndN(NWORD)], a, bom==2 ? (SQLITE_UTF16NATIVE==SQLITE_UTF16LE) : (SQLITE_UTF16NATIVE==SQLITE_UTF16BE), bom!=0);
      if( rndN(4)==0 ) a[n++] = 'q';   /* an odd byte, ignored */
      printf(" text16 "); hex(a, n); printf("\n");
      rc = sqlite3_bind_text16(p, j, a, n, SQLITE_TRANSIENT); break;
    }
    case 8: {
      int n = rndN(8), i;
      for(i=0; i<n; i++) a[i] = (unsigned char)(i*37 + 1);
      printf(" blob "); hex(a, n); printf("\n");
      rc = sqlite3_bind_blob(p, j, a, n, SQLITE_TRANSIENT); break;
    }
    case 9: {
      int n = rndN(5)==0 ? 3000 + rndN(3) : rndN(40);
      printf(" zero %d\n", n); rc = sqlite3_bind_zeroblob(p, j, n); break;
    }
    case 10: {
      int n = rndN(3)==0 ? 2999 + rndN(3) : rndN(40);
      printf(" zero64 %d\n", n); rc = sqlite3_bind_zeroblob64(p, j, n); break;
    }
    case 11: printf(" null\n"); rc = sqlite3_bind_null(p, j); break;
    case 12: {
      sqlite3_int64 *x = sqlite3_malloc(8);
      int bad = rndN(4)==0;
      *x = rndN(1000);
      printf(" ptr %s %lld\n", bad ? "px" : "pv", *x);
      rc = sqlite3_bind_pointer(p, j, x, bad ? "px" : "pv", sqlite3_free); break;
    }
    case 13: {
      /* A long text: past SQLITE_LIMIT_LENGTH (3000) sometimes. */
      int n = 2990 + rndN(20), i;
      for(i=0; i<n; i++) a[i] = 'a' + i%26;
      printf(" long %d\n", n);
      rc = sqlite3_bind_text(p, j, (char*)a, n, SQLITE_TRANSIENT); break;
    }
    case 14: {
      int e = rndN(2) ? SQLITE_UTF16LE : SQLITE_UTF16BE, n;
      n = utf16(azWord[rndN(NWORD)], a, e==SQLITE_UTF16BE, 0);
      printf(" text64 %d ", e); hex(a, n); printf("\n");
      rc = sqlite3_bind_text64(p, j, (char*)a, n, SQLITE_TRANSIENT, e); break;
    }
    default: {
      /* sqlite3_bind_value with a value of another type */
      sqlite3_value *v;
      int t = rndN(4);
      sqlite3_stmt *q;
      static const char *az[] = { "SELECT 17", "SELECT 2.5", "SELECT 'kiwi'", "SELECT x'0102'" };
      sqlite3_prepare_v2(db, az[t], -1, &q, 0);
      sqlite3_step(q);
      v = sqlite3_column_value(q, 0);
      printf(" value %d\n", t);
      rc = sqlite3_bind_value(p, j, v);
      sqlite3_finalize(q);
      break;
    }
  }
  printf("> rc %d\n", rc);
  printErr(db);
}

/* Read column c of the current row with recipe r. */
static void getCol(sqlite3_stmt *p, int c, int r){
  printf("> col %d %d", c, r);
  switch( r ){
    case 0:
      printf(" %d %lld %d", sqlite3_column_type(p, c), sqlite3_column_int64(p, c),
             sqlite3_column_type(p, c));
      break;
    case 1: {
      const unsigned char *z = sqlite3_column_text(p, c);
      int n = sqlite3_column_bytes(p, c);
      printf(" "); hex(z, z ? n : 0);
      printf(" %d %d", n, sqlite3_column_type(p, c));
      break;
    }
    case 2: {
      const unsigned char *z = sqlite3_column_blob(p, c);
      int n = sqlite3_column_bytes(p, c);
      printf(" "); hex(z, z ? n : 0);
      printf(" %d %d", n, sqlite3_column_type(p, c));
      break;
    }
    case 3:
      pdbl(sqlite3_column_double(p, c));
      printf(" %d %d", sqlite3_column_int(p, c), sqlite3_column_type(p, c));
      break;
    case 4: {
      int n16 = sqlite3_column_bytes16(p, c);
      const unsigned char *z = sqlite3_column_text16(p, c);
      int n2 = sqlite3_column_bytes16(p, c);
      printf(" %d ", n16); hex(z, z ? n2 : 0);
      printf(" %d %d", sqlite3_column_bytes(p, c), sqlite3_column_type(p, c));
      break;
    }
    case 5: {
      sqlite3_value *v = sqlite3_value_dup(sqlite3_column_value(p, c));
      const unsigned char *z;
      printf(" %d %d %d %d %d", sqlite3_value_type(v), sqlite3_value_subtype(v),
             sqlite3_value_frombind(v), sqlite3_value_nochange(v),
             sqlite3_value_type(v)==SQLITE_TEXT ? sqlite3_value_encoding(v) : 0);
      printf(" %lld", sqlite3_value_int64(v));
      z = sqlite3_value_text(v);
      printf(" "); hex(z, z ? sqlite3_value_bytes(v) : 0);
      sqlite3_value_free(v);
      break;
    }
    case 6: {
      const unsigned char *z = sqlite3_column_text(p, c);
      printf(" "); hex(z, z ? (int)strlen((char*)z) : 0);
      printf(" %d %lld", sqlite3_column_type(p, c), sqlite3_column_int64(p, c));
      pdbl(sqlite3_column_double(p, c));
      break;
    }
    default: {
      int n = sqlite3_column_bytes(p, c);
      const unsigned char *z = sqlite3_column_blob(p, c);
      printf(" %d ", n); hex(z, z ? n : 0);
      z = sqlite3_column_text16(p, c);
      printf(" "); hex(z, z ? sqlite3_column_bytes16(p, c) : 0);
      break;
    }
  }
  printf("\n");
}

static void doStep(sqlite3 *db, int s){
  sqlite3_stmt *p = apSlot[s];
  int rc;
  printf("step %d\n", s);
  rc = sqlite3_step(p);
  checkReprepare(s);
  printf("> step %d %d %d\n", rc, sqlite3_data_count(p), sqlite3_stmt_busy(p));
  printErr(db);
  if( rc==SQLITE_ROW && rndN(4) ){
    int n = sqlite3_column_count(p), c;
    int nc = n + (rndN(6)==0);
    int aR[20];
    printf("get %d", s);
    for(c=0; c<nc; c++){ aR[c] = rndN(8); printf(" %d", aR[c]); }
    printf("\n");
    for(c=0; c<nc; c++) getCol(p, c, aR[c]);
    printErr(db);
  }
}

static void doNames(int s){
  sqlite3_stmt *p = apSlot[s];
  int n = sqlite3_column_count(p), c, k;
  printf("names %d\n", s);
  for(c=-1; c<=n; c++){
    for(k=0; k<5; k++){
      const char *z;
      const unsigned char *z16;
      /* (Each pointer is printed before the next call: getting the UTF-16
      ** name converts the stored name, which frees the UTF-8 one.) */
      switch( k ){
        case 0: z = sqlite3_column_name(p, c); break;
        case 1: z = sqlite3_column_decltype(p, c); break;
        case 2: z = sqlite3_column_database_name(p, c); break;
        case 3: z = sqlite3_column_table_name(p, c); break;
        default: z = sqlite3_column_origin_name(p, c); break;
      }
      printf("> name %d %d ", c, k); hexz(z); printf(" ");
      switch( k ){
        case 0: z16 = sqlite3_column_name16(p, c); break;
        case 1: z16 = sqlite3_column_decltype16(p, c); break;
        case 2: z16 = sqlite3_column_database_name16(p, c); break;
        case 3: z16 = sqlite3_column_table_name16(p, c); break;
        default: z16 = sqlite3_column_origin_name16(p, c); break;
      }
      if( z16 ){ int m = 0; while( z16[m] || z16[m+1] ) m += 2; hex(z16, m); }
      else printf("N");
      printf("\n");
    }
  }
}

static void doInfo(sqlite3 *db, int s){
  sqlite3_stmt *p = apSlot[s];
  int n = sqlite3_bind_parameter_count(p), i;
  printf("about %d\n", s);
  printf("> sql "); hexz(sqlite3_sql(p)); printf("\n");
  printf("> flags %d %d %d %d %d %d %d\n", sqlite3_stmt_readonly(p),
         sqlite3_stmt_isexplain(p), sqlite3_stmt_busy(p), sqlite3_expired(p),
         n, sqlite3_column_count(p), sqlite3_data_count(p));
  for(i=0; i<=n+1; i++){
    const char *z = sqlite3_bind_parameter_name(p, i);
    printf("> param %d ", i); hexz(z);
    if( z ) printf(" %d", sqlite3_bind_parameter_index(p, z));
    printf("\n");
  }
  printf("> index %d %d\n", sqlite3_bind_parameter_index(p, ":nope"),
         sqlite3_bind_parameter_index(p, "?1"));
  printf("> status");
  for(i=0; i<9; i++) printf(" %d", sqlite3_stmt_status(p, i, 0));
  printf("\n");
}

static void scenario(const char *zDir, int iScen){
  static const char *azEnc[] = { "UTF-8", "UTF-16le", "UTF-16be" };
  char zMain[512], zSql[300];
  sqlite3 *db;
  int i, s;

  sqlite3_snprintf(sizeof(zMain), zMain, "%s/main.db", zDir);
  unlink(zMain);
  sqlite3_open(zMain, &db);
  sqlite3_snprintf(sizeof(zSql), zSql, "PRAGMA encoding='%s'; PRAGMA page_size=1024;",
                   azEnc[iScen%3]);
  sqlite3_exec(db, zSql, 0, 0, 0);
  sqlite3_exec(db,
    "CREATE TABLE t1(a INTEGER PRIMARY KEY, b TEXT UNIQUE, c REAL, d BLOB,"
    "  e NOT NULL DEFAULT 0, CHECK(c IS NULL OR c < 60));"
    "CREATE INDEX t1c ON t1(c);"
    "CREATE TABLE t2(x TEXT COLLATE NOCASE, y);"
    "CREATE INDEX t2x ON t2(x);", 0, 0, 0);
  for(i=1; i<=30; i++){
    sqlite3_snprintf(sizeof(zSql), zSql,
      "INSERT INTO t1 VALUES(%d, '%s%d', %d.5, x'%02x%02x', %d);"
      "INSERT INTO t2 VALUES('%s', %d);",
      i*3, azWord[i%NWORD], i, i%40, i, i*7%256, i%4, azWord[(i*5)%NWORD], i%5);
    sqlite3_exec(db, zSql, 0, 0, 0);
  }
  sqlite3_close(db);

  printf("scenario %d %d\n", iScen, iScen%3 + 1);
  {
    i64 n; unsigned char *a = readFile(zMain, &n);
    printf("file "); hex(a, (int)n); printf("\n");
    free(a);
  }
  sqlite3_open(zMain, &db);
  registerFuncs(db);
  sqlite3_create_function(db, "ptrv", 1, SQLITE_UTF8, 0, ptrvFunc, 0, 0);
  sqlite3_limit(db, SQLITE_LIMIT_LENGTH, 3000);
  printf("limit 3000\n");
  sqlite3_trace_v2(db, SQLITE_TRACE_PROFILE, profileCb, 0);
  if( iScen>=3 ){
    sqlite3_extended_result_codes(db, 1);
    printf("extcodes 1\n");
  }
  for(s=0; s<NSLOT; s++){ apSlot[s] = 0; }
  /* Load the schema (as the first prepare would) and report it. */
  sqlite3_exec(db, "SELECT 1 FROM t1 LIMIT 0", 0, 0, 0);
  printf("schema %d %d\n", db->aDb[0].pSchema->schema_cookie, db->aDb[0].pSchema->iGeneration);
  for(i=0; i<700; i++){
    int x = rndN(100);
    s = rndN(NSLOT);
    if( apSlot[s]==0 || x<4 ){
      if( apSlot[s] ){
        printf("finalize %d\n", s);
        printf("> rc %d\n", sqlite3_finalize(apSlot[s]));
        printErr(db);
        apSlot[s] = 0;
      }
      doPrepare(db, s);
    }else if( x<30 ){
      doBind(db, s);
    }else if( x<62 ){
      doStep(db, s);
    }else if( x<70 ){
      int rc;
      printf("reset %d\n", s);
      rc = sqlite3_reset(apSlot[s]);
      printf("> rc %d\n", rc);
      printErr(db);
    }else if( x<72 ){
      printf("clear %d\n", s);
      printf("> rc %d\n", sqlite3_clear_bindings(apSlot[s]));
    }else if( x<75 ){
      doNames(s);
    }else if( x<79 ){
      doInfo(db, s);
    }else if( x<81 ){
      int op = rndN(9), r = rndN(2);
      printf("status %d %d %d\n", s, op, r);
      printf("> %d\n", sqlite3_stmt_status(apSlot[s], op, r));
      if( op==SQLITE_STMTSTATUS_REPREPARE && r ) aRep[s] = 0;
    }else if( x<84 ){
      int m = rndN(4) - (rndN(8)==0);   /* -1 .. 3 */
      int rc;
      /* If preparing again fails (it can when interrupted), C leaves the
      ** new mode set on the old program, which may have too few
      ** registers for the listing: the next step writes past them.  The
      ** port keeps the old mode (tested in Rust); avoid it here. */
      if( sqlite3_is_interrupted(db) ) continue;
      printf("explain %d %d\n", s, m);
      rc = sqlite3_stmt_explain(apSlot[s], m);
      checkReprepare(s);
      printf("> rc %d %d %d\n", rc, sqlite3_stmt_isexplain(apSlot[s]),
             sqlite3_column_count(apSlot[s]));
      printErr(db);
    }else if( x<86 ){
      int c = rndN(2);
      printf("expire %d\n", c);
      if( c==0 ){
        int on;
        sqlite3_db_config(db, SQLITE_DBCONFIG_TRIGGER_EQP, -1, &on);
        sqlite3_db_config(db, SQLITE_DBCONFIG_TRIGGER_EQP, !on, 0);
      }else{
        sqlite3_set_authorizer(db, 0, 0);
      }
    }else if( x<88 ){
      int t = rndN(NSLOT);
      printf("transfer %d %d\n", s, t);
      if( apSlot[t]==0 || t==s ){ printf("> -\n"); }
      else printf("> rc %d\n", sqlite3_transfer_bindings(apSlot[s], apSlot[t]));
    }else if( x<89 ){
      int on = rndN(2);
      printf("extcodes %d\n", on);
      sqlite3_extended_result_codes(db, on);
    }else if( x<92 ){
      const unsigned char *z;
      int m = 0;
      printf("errmsg16\n");
      z = sqlite3_errmsg16(db);
      while( z[m] || z[m+1] ) m += 2;
      printf("> "); hex(z, m); printf("\n");
      printErr(db);
    }else if( x<93 && rndN(4)==0 ){
      printf("interrupt\n");
      sqlite3_interrupt(db);
    }else{
      doStep(db, s);
    }
  }
  for(s=0; s<NSLOT; s++){
    if( apSlot[s] ){
      printf("finalize %d\n", s);
      printf("> rc %d\n", sqlite3_finalize(apSlot[s]));
      printErr(db);
    }
  }
  sqlite3_close(db);
}

int main(int argc, char **argv){
  int i;
  if( argc!=2 ){ fprintf(stderr, "usage: %s WORKDIR\n", argv[0]); return 1; }
  for(i=0; i<6; i++) scenario(argv[1], i);
  return 0;
}
