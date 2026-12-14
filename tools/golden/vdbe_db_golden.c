/*
** Golden data for running VDBE programs against database files (Phase 5
** step 3b: cursors, the b-tree opcodes, transactions, statement
** transactions, savepoints, and the multi-file commit).
**
** For each scenario C builds a database with SQL (and attaches a second
** one), then prints:
**
**   pmasz N                 SQLITE_CONFIG_PMASZ (once, first)
**   scenario N ...          the settings
**   cache N                 PRAGMA cache_size on main, if set
**   tdepth N                SQLITE_LIMIT_TRIGGER_DEPTH, if set
**   (P4 "funcdef NAME NARG" and "funcctx NAME NARG ARGC IOP" name one of
**   the test functions below)
**   sub ID NMEM NCSR TOK N  a trigger program and its N instructions,
**                           printed before "ready" for the statement that
**                           calls it (P4 "program ID")
**   file I HEX              each database file as it is before the run
**   schema I COOKIE GEN FF  what the VDBE checks against for database I
**   stmt K SQL              each statement template, prepared once, with
**   ready ... / op ...      its program as the compiler made it
**                           (or "skip OPNAME" if step 3b cannot run it)
**   reprepare K             statement K had expired: prepared again
**   exec K VALUES           one execution with these bound values, then
**   row ... / done / error  its rows and result (after 40 rows,
**   rows N FNV              the number and a hash of the rest)
**   status FS AI VM FM FH   its counters (full-scan steps, automatic-index
**                           steps, VM steps, Bloom filter misses and hits)
**   state CH TOTAL ROWID AC sqlite3_changes, total_changes,
**                           last_insert_rowid and autocommit afterwards
**   hash I SIZE FNV         outside a transaction: each database file
**   hold K VALUES           step statement K once and leave it running
**   more                    step the held statement once more
**   release                 reset the held statement (then status, state)
**
** The Rust test writes the files, loads the programs, makes the same
** executions on its own connection and must print the same; the file
** hashes show the files are byte for byte the same.
**
** Built against the amalgamation (#include "sqlite3.c"
#include <stdarg.h>).
** Usage: vdbe_db_golden WORKDIR > vdbe_db.txt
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
  "aerr", 0 };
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

static int printProgram(sqlite3_stmt *pStmt){
  Vdbe *v = (Vdbe*)pStmt;
  int nMem;
  nSeen = 0;
  if( !opsOk(v->aOp, v->nOp) ) return 0;
  nSub = 0;
  printSubs(v->aOp, v->nOp);
  nMem = v->nMem - v->nCursor - ((v->nCursor==0 && v->nMem>0) ? 1 : 0);
  printf("ready %d %d %d %d %d %d\n", nMem, v->nCursor, v->nVar, v->nOp,
         v->changeCntOn, v->usesStmtJournal);
  printOps(v->aOp, v->nOp);
  return 1;
}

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
      case P4_TABLE: printf(" table %s %d", pOp->p4.pTab->zName, HasRowid(pOp->p4.pTab)); break;
      case P4_INDEX: printf(" index %s", pOp->p4.pIdx->zName); break;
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

/* ------------------------------------------------------------------ */
/* Values                                                              */
/* ------------------------------------------------------------------ */
static const char *azWord[] = { "a", "b", "c", "apple", "Apple", "banana",
  "cherry", "x", "zz", "m", "mango", "", "q", "kiwi", "lemon", "Z" };
#define NWORD (int)(sizeof(azWord)/sizeof(azWord[0]))

/* Bind one random value to parameter i, printing it.  kind: 0 any,
** 1 a key-like integer, 2 a word, 3 a long blob, 4 a zeroblob, 5 a real
** near the rowids (some negative), 6 a small integer, 7 a small rowid
** that can be negative. */
static void bindRandom(sqlite3_stmt *p, int i, int kind){
  int k = kind==0 ? (int)rndN(11) : kind==1 ? 0 : kind==2 ? 3 : kind==3 ? 9
        : kind==4 ? 10 : kind==5 ? 11 : kind==6 ? 12 : 13;
  switch( k ){
    case 11: {
      double r = (double)rndN(1400) / 8.0 - 15.0; u64 b; memcpy(&b,&r,8);
      printf(" real %016llx", b); sqlite3_bind_double(p, i, r); break;
    }
    case 12: case 13: {
      i64 x = (i64)rndN(16) - (k==13 ? 12 : 0);
      printf(" int %lld", x); sqlite3_bind_int64(p, i, x); break;
    }
    case 0: case 1: case 2: {
      i64 x = (i64)rndN(kind==1 ? 160 : 400) - (kind==1 ? 0 : 50);
      printf(" int %lld", x); sqlite3_bind_int64(p, i, x); break;
    }
    case 3: case 4: case 5: {
      const char *z = azWord[rndN(NWORD)];
      printf(" text "); hexz(z); sqlite3_bind_text(p, i, z, -1, SQLITE_STATIC); break;
    }
    case 6: {
      double r = ((double)(int)rndN(4000) - 1000.0) / 8.0; u64 b; memcpy(&b,&r,8);
      printf(" real %016llx", b); sqlite3_bind_double(p, i, r); break;
    }
    case 7: printf(" null"); sqlite3_bind_null(p, i); break;
    case 8: {
      static const unsigned char a[] = { 1, 2, 3, 0, 255 };
      int n = rndN(6);
      printf(" blob "); hex(a, n); sqlite3_bind_blob(p, i, a, n, SQLITE_STATIC); break;
    }
    case 10: {
      int n = rndN(3)==0 ? 3000 + rndN(2000) : rndN(200);
      printf(" zero %d", n); sqlite3_bind_zeroblob(p, i, n); break;
    }
    default: {
      static unsigned char a[5000];
      /* Overflow pages at every page size, sometimes long chains. */
      int n = rndN(5)==0 ? 4100 + rndN(600) : 300 + rndN(1200), j;
      for(j=0; j<n; j++) a[j] = (unsigned char)(j*7 + n);
      /* TRANSIENT: the buffer is reused for the next parameter. */
      printf(" blob "); hex(a, n); sqlite3_bind_blob(p, i, a, n, SQLITE_TRANSIENT); break;
    }
  }
}

/* ------------------------------------------------------------------ */
/* Statements                                                          */
/* ------------------------------------------------------------------ */
typedef struct Tmpl Tmpl;
struct Tmpl { const char *zSql; int w; const char *zKinds; };
static const Tmpl aTmpl[] = {
  /* Reads */
  { "SELECT * FROM t1", 1, "" },
  { "SELECT a, b, f FROM t1 WHERE a = ?1", 4, "1" },
  { "SELECT a, c FROM t1 WHERE a BETWEEN ?1 AND ?2", 3, "11" },
  { "SELECT b, a FROM t1 WHERE b = ?1", 4, "2" },
  { "SELECT b FROM t1 WHERE b > ?1 ORDER BY b LIMIT 5", 3, "2" },
  { "SELECT c, e FROM t1 WHERE c < ?1 ORDER BY c DESC", 3, "0" },
  { "SELECT a, d, f FROM t1 WHERE b >= ?1 AND b < ?2", 3, "22" },
  { "SELECT t1.a, w.v FROM t1 JOIN w ON w.k = t1.b WHERE t1.a < ?1", 3, "1" },
  { "SELECT t1.a, w.v FROM t1 LEFT JOIN w ON w.k = t1.b AND w.v > ?1", 2, "0" },
  { "SELECT DISTINCT b FROM t1 WHERE a > ?1", 2, "1" },
  { "SELECT a FROM t1 WHERE b IN (SELECT k FROM w WHERE v < ?1)", 2, "0" },
  { "SELECT count(*) FROM t1", 2, "" },
  { "SELECT x, y, z FROM u WHERE x > ?1", 2, "0" },
  { "SELECT id, data FROM big WHERE id = ?1", 2, "1" },
  { "SELECT k, v FROM w WHERE k > ?1 LIMIT ?2", 3, "21" },
  { "SELECT ?1 IN (SELECT b FROM t1)", 2, "2" },
  { "SELECT a FROM t1 WHERE e IS NULL OR e = ?1", 2, "0" },
  { "SELECT a FROM t1 UNION SELECT v FROM w", 1, "" },
  { "SELECT p, q FROM aux.ax WHERE q > ?1", 2, "2" },
  { "SELECT t1.a, ax.q FROM t1, aux.ax WHERE ax.p = t1.a AND t1.a > ?1", 2, "1" },
  { "SELECT a FROM t1 WHERE a > ?1 LIMIT 3 OFFSET 2", 2, "1" },
  { "SELECT k FROM w WHERE v BETWEEN ?1 AND ?2", 2, "00" },
  { "SELECT a FROM t1 WHERE a < ?1 ORDER BY a DESC LIMIT 4", 2, "1" },
  { "SELECT b FROM t1 WHERE b <= ?1 ORDER BY b DESC LIMIT 4", 2, "2" },
  { "SELECT b, a FROM t1 WHERE b > ?1 AND b <= ?2", 2, "22" },
  { "SELECT a FROM t1 ORDER BY a DESC LIMIT 1", 1, "" },
  { "SELECT t1.a, s.v FROM t1 LEFT JOIN (SELECT k, v FROM w WHERE v > ?1) s ON s.k = t1.b", 2, "0" },
  { "WITH c AS MATERIALIZED (SELECT a, b FROM t1 WHERE a < ?1) SELECT x.a, y.b FROM c x JOIN c y ON y.a = x.a", 2, "1" },
  { "SELECT t1.a, u.y FROM t1, u WHERE u.z = t1.e AND t1.a < ?1", 2, "1" },
  { "SELECT a FROM t1 WHERE b NOT IN (SELECT k FROM w)", 1, "" },
  { "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM c WHERE x<?1) SELECT x FROM c", 2, "1" },
  { "SELECT a FROM t1 WHERE d IS NULL AND a > ?1", 2, "1" },
  { "SELECT count(*) FROM w", 1, "" },
  { "SELECT a, b FROM t1 WHERE b IN ('apple', 'kiwi', ?1) AND c > ?2", 2, "20" },
  { "SELECT b FROM t1 WHERE b >= ?1 AND b < ?2 ORDER BY b DESC", 2, "22" },
  { "SELECT t1.a, s.vv FROM t1 LEFT JOIN (SELECT k, v+1 AS vv FROM w) s ON s.k = t1.b", 1, "" },
  { "SELECT a FROM t1 WHERE b IN (SELECT k FROM w) AND c IN (?1,?2)", 2, "00" },
  { "SELECT a FROM t1 WHERE c = ?1 AND e IN (?2,?3,?4)", 2, "0111" },
  { "SELECT t1.a, t2.b, u.y FROM t1 CROSS JOIN t2 CROSS JOIN u WHERE t2.a = t1.a AND u.rowid = t1.e", 2, "" },
  { "SELECT t1.a, w.v, u.y FROM t1, w, u WHERE w.k = t1.b AND u.x = w.v AND t1.a < ?1", 2, "1" },
  /* The sorter (equal keys come out in an order that depends on its
  ** algorithm), ORDER BY with LIMIT, RowSets. */
  { "SELECT a, e FROM t1 ORDER BY e", 2, "" },
  { "SELECT b, e, a FROM t1 WHERE a > ?1 ORDER BY e DESC, b", 2, "1" },
  { "SELECT a, d FROM t1 ORDER BY d", 1, "" },
  { "SELECT x, y, z FROM u ORDER BY y DESC", 1, "" },
  { "SELECT k, v FROM w ORDER BY v DESC, k", 1, "" },
  { "SELECT id, data FROM big ORDER BY data DESC", 1, "" },
  { "SELECT a.a, b.e, b.b FROM t1 a, t1 b WHERE a.a < ?1 ORDER BY b.e", 2, "1" },
  { "SELECT a.e, b.e, a.b FROM t1 a, t1 b WHERE b.a < ?1 ORDER BY 1, 2", 1, "1" },
  { "SELECT DISTINCT e FROM t1 ORDER BY e DESC", 1, "" },
  { "SELECT x, y FROM u ORDER BY y LIMIT ?1", 2, "1" },
  { "SELECT a, c FROM t1 WHERE e < ?1 ORDER BY c DESC LIMIT 5 OFFSET 2", 1, "1" },
  { "SELECT a FROM t1 WHERE b = ?1 OR c = ?2", 2, "20" },
  /* Rowid seeks with keys of every type (reals, text, NULL, blobs). */
  { "SELECT a, b FROM t1 WHERE a >= ?1 LIMIT 4", 2, "0" },
  { "SELECT a FROM t1 WHERE a < ?1 ORDER BY a DESC LIMIT 3", 2, "0" },
  { "SELECT a FROM t1 WHERE a > ?1 AND a <= ?2", 2, "00" },
  { "SELECT a, c FROM t1 WHERE a = ?1", 2, "0" },
  { "SELECT a, b FROM t1 WHERE a = ?1", 2, "5" },
  { "SELECT a FROM t1 WHERE a >= ?1 AND a < ?2", 2, "55" },
  { "SELECT a FROM t1 WHERE a > ?1 LIMIT 2", 2, "5" },
  { "SELECT a FROM t1 WHERE a <= ?1 ORDER BY a DESC LIMIT 2", 2, "5" },
  { "INSERT OR REPLACE INTO t1(a, b) VALUES(?1, ?2)", 2, "72" },
  { "SELECT id, s FROM ai WHERE id > ?1", 1, "1" },
  /* Writes */
  { "INSERT INTO t1(b,c,d,e) VALUES(?1,?2,?3,?4)", 6, "2000" },
  { "INSERT INTO t1 VALUES(?1,?2,?3,?4,?5,?6)", 4, "120000" },
  { "INSERT OR REPLACE INTO t1(a,b) VALUES(?1,?2)", 3, "12" },
  { "INSERT OR IGNORE INTO u(x,y,z) VALUES(?1,?2,?3)", 3, "000" },
  { "INSERT INTO u(x,z) VALUES(?1,?2)", 3, "00" },
  { "UPDATE t1 SET b = ?2 WHERE a = ?1", 4, "12" },
  { "UPDATE t1 SET c = c + ?1 WHERE b < ?2", 2, "02" },
  { "DELETE FROM t1 WHERE a = ?1", 3, "1" },
  { "DELETE FROM t1 WHERE c > ?1", 1, "0" },
  { "INSERT INTO w VALUES(?1, ?2)", 4, "20" },
  { "UPDATE w SET v = ?2 WHERE k = ?1", 3, "20" },
  { "DELETE FROM w WHERE v < ?1", 1, "0" },
  { "INSERT INTO t2 SELECT * FROM t1 WHERE a > ?1", 1, "1" },
  { "INSERT INTO t2 SELECT * FROM t1", 1, "" },
  { "DELETE FROM t2", 1, "" },
  { "INSERT INTO big VALUES(?1, ?2)", 2, "13" },
  { "UPDATE big SET data = ?2 WHERE id = ?1", 2, "13" },
  { "UPDATE u SET x = x + 1", 1, "" },
  { "INSERT INTO aux.ax(q) VALUES(?1)", 3, "2" },
  { "UPDATE aux.ax SET q = ?2 WHERE p = ?1", 2, "12" },
  { "INSERT INTO t1(b) SELECT q FROM aux.ax WHERE p > ?1", 1, "1" },
  { "INSERT INTO w(k,v) VALUES(?1,?2) ON CONFLICT(k) DO UPDATE SET v = v + excluded.v", 2, "20" },
  { "REPLACE INTO w VALUES(?1, ?2)", 2, "20" },
  { "DELETE FROM aux.ax WHERE p < ?1", 1, "1" },
  { "INSERT INTO t1(b, d) VALUES(?1, ?2)", 2, "24" },
  /* Writers that return rows: held part-way, they keep a write active. */
  { "UPDATE t1 SET c = c + 1 WHERE a < ?1 RETURNING a, c", 2, "1" },
  { "DELETE FROM w WHERE v > ?1 RETURNING k", 1, "0" },
  { "INSERT INTO aux.ax(q) VALUES(?1), (?2) RETURNING p", 2, "22" },
  { "UPDATE OR FAIL u SET x = x + ?1", 2, "1" },
  { "INSERT OR FAIL INTO u(x, y) SELECT a, 1 FROM t1 WHERE a < ?1", 2, "1" },
  { "UPDATE OR ROLLBACK u SET x = ?1 WHERE x < ?2", 1, "11" },
  { "UPDATE OR IGNORE u SET x = x - ?1", 1, "1" },
  { "INSERT INTO ai(s) VALUES(?1)", 3, "0" },
  { "INSERT INTO ai VALUES(?1, ?2)", 2, "10" },
  { "DELETE FROM ai WHERE id > ?1", 2, "6" },
  /* Triggers and foreign keys. */
  { "INSERT INTO pa(name) VALUES(?1)", 2, "2" },
  { "INSERT INTO ch(pid, pname) VALUES(?1, ?2)", 3, "62" },
  { "DELETE FROM pa WHERE id = ?1", 2, "6" },
  { "UPDATE pa SET name = ?2 WHERE id = ?1", 2, "62" },
  { "UPDATE pa SET id = ?2 WHERE id = ?1", 1, "66" },
  { "INSERT OR REPLACE INTO pa VALUES(?1, ?2)", 1, "62" },
  { "INSERT INTO ch2 VALUES(?1, ?2)", 2, "62" },
  { "DELETE FROM ch2 WHERE a = ?1", 1, "6" },
  { "UPDATE ch2 SET a = ?2 WHERE a = ?1", 1, "66" },
  { "INSERT INTO vw VALUES(?1, ?2)", 2, "12" },
  { "SELECT n, tag, v FROM log WHERE n > ?1", 2, "1" },
  { "DELETE FROM log WHERE n < ?1", 1, "1" },
  { "INSERT INTO u(x, z) VALUES(?1, ?2)", 2, "66" },
  { "UPDATE u SET x = ?1 WHERE x = ?2", 2, "66" },
  { "SELECT id, pid, pname FROM ch", 1, "" },
  { "SELECT a, b FROM ch2", 1, "" },
  /* Function calls, aggregates and window functions (with the test
  ** functions above). */
  { "SELECT a, half(c), half(b), half(d) FROM t1 WHERE a < ?1", 2, "1" },
  { "SELECT tag(a, b), tag(e, d), b FROM t1 WHERE a > ?1 LIMIT 5", 2, "1" },
  { "SELECT errf(?1)", 3, "6" },
  { "SELECT a, errf(e % 16) FROM t1 WHERE a < ?1", 2, "1" },
  { "SELECT aux(b), aux('k'), aux(?1) FROM t1 WHERE a < ?1", 2, "6" },
  { "SELECT e, isum(a), cat(b) FROM t1 GROUP BY e", 2, "" },
  { "SELECT b, isum(DISTINCT e), cat(DISTINCT e) FROM t1 WHERE a > ?1 GROUP BY b", 2, "1" },
  { "SELECT isum(a), cat(b), isum(e), isum(a, e, c) FROM t1 WHERE a > ?1", 2, "1" },
  { "SELECT e, isum(a) FROM t1 GROUP BY e HAVING isum(a) > ?1 ORDER BY 2", 2, "1" },
  { "SELECT aerr(e) FROM t1 WHERE a < ?1", 2, "6" },
  { "SELECT e, aerr(a) FROM t1 GROUP BY e", 1, "" },
  { "SELECT a, cat(b) OVER (ORDER BY a ROWS BETWEEN 1 PRECEDING AND 1 FOLLOWING) FROM t1 WHERE a < ?1", 2, "1" },
  { "SELECT a, isum(e) OVER (PARTITION BY b ORDER BY a), cat(e) OVER w FROM t1 WINDOW w AS (ORDER BY a ROWS 2 PRECEDING)", 1, "" },
  { "SELECT k, cat(v) OVER (ORDER BY k RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) FROM w", 1, "" },
  { "UPDATE t1 SET c = half(c) WHERE a = ?1", 2, "1" },
  { "INSERT INTO log(tag, v) SELECT tag(e, b), isum(a) FROM t1 GROUP BY e", 1, "" },
  { "INSERT INTO chk(x) VALUES(?1)", 2, "0" },
  { "UPDATE chk SET x = x + ?1", 1, "6" },
  { "SELECT x, y FROM chk", 1, "" },
  { "SELECT b, e, a FROM t1 ORDER BY b, e", 1, "" },
  { "SELECT b, e FROM t1 WHERE b > ?1 ORDER BY b, e DESC", 1, "2" },
  /* For the opening script only. */
  { "INSERT INTO ch2 VALUES(99, 'z')", 0, "" },
  { "INSERT INTO ch2 VALUES(98, 'a'), (97, 'zz')", 0, "" },
  { "DELETE FROM t1 WHERE e IN (SELECT v FROM w WHERE k > ?1)", 1, "2" },
  { "DELETE FROM t2 WHERE b IN (SELECT k FROM w WHERE v < ?1)", 1, "0" },
  { "UPDATE t1 SET e = e + 1 WHERE b = ?1 OR c = ?2", 2, "20" },
  { "DELETE FROM ai WHERE id > 3", 0, "" },  /* the opening script's */
  /* Transactions */
  { "BEGIN", 3, "" },
  { "BEGIN IMMEDIATE", 1, "" },
  { "COMMIT", 3, "" },
  { "ROLLBACK", 2, "" },
  { "SAVEPOINT s1", 3, "" },
  { "RELEASE s1", 2, "" },
  { "ROLLBACK TO s1", 3, "" },
  { "SAVEPOINT S1", 1, "" },
  { "SAVEPOINT s2", 1, "" },
  { "RELEASE s2", 1, "" },
  { "ROLLBACK TO s2", 1, "" },
  { "END", 1, "" },
  /* Pragmas */
  { "PRAGMA user_version", 1, "" },
  { "PRAGMA user_version = 7", 1, "" },
  { "PRAGMA aux.user_version = 9", 1, "" },
  { "PRAGMA page_count", 1, "" },
  { "PRAGMA max_page_count", 1, "" },
  { "PRAGMA schema_version", 1, "" },
  { "PRAGMA incremental_vacuum(2)", 1, "" },
};
#define NTMPL (int)(sizeof(aTmpl)/sizeof(aTmpl[0]))

static void build(sqlite3 *db, int nRow){
  int i;
  sqlite3_stmt *p;
  sqlite3_exec(db,
    "CREATE TABLE t1(a INTEGER PRIMARY KEY, b TEXT, c REAL, d BLOB, e);"
    "CREATE INDEX t1b ON t1(b);"
    "CREATE INDEX t1ce ON t1(c DESC, e);"
    "CREATE TABLE w(k TEXT PRIMARY KEY, v INT) WITHOUT ROWID;"
    "CREATE TABLE u(x UNIQUE, y NOT NULL DEFAULT 5, z CHECK(z IS NULL OR z>0));"
    "CREATE TABLE t2(a INTEGER PRIMARY KEY, b TEXT, c REAL, d BLOB, e, f DEFAULT 'zz');"
    "CREATE TABLE big(id INTEGER PRIMARY KEY, data BLOB);"
    "CREATE TABLE ai(id INTEGER PRIMARY KEY AUTOINCREMENT, s);"
    "INSERT INTO ai(s) VALUES('one'), ('two');", 0, 0, 0);
  sqlite3_prepare_v2(db, "INSERT INTO t1(b,c,d,e) VALUES(?1,?2,?3,?4)", -1, &p, 0);
  for(i=0; i<nRow; i++){
    sqlite3_bind_text(p, 1, azWord[rndN(NWORD)], -1, SQLITE_STATIC);
    sqlite3_bind_double(p, 2, (double)(int)rndN(1000)/4.0);
    if( rndN(3) ) sqlite3_bind_null(p, 3); else sqlite3_bind_zeroblob(p, 3, rndN(30));
    sqlite3_bind_int(p, 4, rndN(50));
    sqlite3_step(p); sqlite3_reset(p);
  }
  sqlite3_finalize(p);
  /* Old rows lack column f: OP_Column gives the default from P4. */
  sqlite3_exec(db, "ALTER TABLE t1 ADD COLUMN f DEFAULT 'zz'", 0, 0, 0);
  sqlite3_prepare_v2(db, "INSERT OR IGNORE INTO w VALUES(?1, ?2)", -1, &p, 0);
  for(i=0; i<nRow/3; i++){
    sqlite3_bind_text(p, 1, azWord[rndN(NWORD)], -1, SQLITE_STATIC);
    sqlite3_bind_int(p, 2, rndN(100));
    sqlite3_step(p); sqlite3_reset(p);
  }
  sqlite3_finalize(p);
  sqlite3_prepare_v2(db, "INSERT OR IGNORE INTO u VALUES(?1, ?2, ?3)", -1, &p, 0);
  for(i=0; i<nRow/4; i++){
    sqlite3_bind_int(p, 1, rndN(60));
    sqlite3_bind_int(p, 2, rndN(9));
    sqlite3_bind_int(p, 3, 1+rndN(9));
    sqlite3_step(p); sqlite3_reset(p);
  }
  sqlite3_finalize(p);
  sqlite3_prepare_v2(db, "INSERT INTO big VALUES(?1, zeroblob(?2))", -1, &p, 0);
  for(i=1; i<=4; i++){
    sqlite3_bind_int(p, 1, i);
    sqlite3_bind_int(p, 2, 300*i + rndN(1500) + (i==4 ? 4000 : 0));
    sqlite3_step(p); sqlite3_reset(p);
  }
  sqlite3_finalize(p);
  /* Triggers (with RAISE, WHEN, INSTEAD OF, and triggers that fire each
  ** other or themselves) and foreign keys (immediate and deferred, with
  ** CASCADE and SET NULL actions). */
  sqlite3_exec(db,
    "CREATE TABLE log(n INTEGER PRIMARY KEY, tag TEXT, v);"
    "CREATE TABLE pa(id INTEGER PRIMARY KEY, name TEXT UNIQUE);"
    "CREATE TABLE ch(id INTEGER PRIMARY KEY,"
    "  pid INTEGER REFERENCES pa(id) ON DELETE CASCADE,"
    "  pname TEXT REFERENCES pa(name) ON UPDATE CASCADE ON DELETE SET NULL);"
    "CREATE TABLE ch2(a INTEGER REFERENCES pa(id) DEFERRABLE INITIALLY DEFERRED, b);"
    "CREATE VIEW vw AS SELECT a, b FROM t1;"
    "INSERT INTO pa VALUES(1,'a'),(2,'b'),(3,'c'),(4,'kiwi'),(5,'m');"
    "INSERT INTO ch(pid,pname) VALUES(1,'a'),(2,'b'),(2,'c'),(5,'kiwi'),(NULL,'m');"
    "INSERT INTO ch2 VALUES(1,'x'),(3,'y');"
    "CREATE TRIGGER t1_ins AFTER INSERT ON t1 WHEN new.e > 40 BEGIN"
    "  INSERT INTO log(tag, v) VALUES('t1ins', new.a); END;"
    "CREATE TRIGGER t1_upd BEFORE UPDATE OF b ON t1 WHEN new.b = 'x' BEGIN"
    "  SELECT RAISE(IGNORE); END;"
    "CREATE TRIGGER t1_del AFTER DELETE ON t1 WHEN old.e < 3 BEGIN"
    "  INSERT INTO log(tag, v) VALUES('t1del', old.b); END;"
    "CREATE TRIGGER w_del AFTER DELETE ON w BEGIN"
    "  UPDATE u SET y = y + 1 WHERE x = old.v; END;"
    "CREATE TRIGGER u_ins BEFORE INSERT ON u WHEN new.z = 7 BEGIN"
    "  SELECT RAISE(ABORT, 'seven'); END;"
    "CREATE TRIGGER u_upd BEFORE UPDATE ON u WHEN new.x = 13 BEGIN"
    "  SELECT RAISE(FAIL, 'thirteen'); END;"
    "CREATE TRIGGER log_ins AFTER INSERT ON log WHEN new.tag = 't1ins' BEGIN"
    "  INSERT INTO log(tag, v) VALUES('again', 0);"
    "  INSERT INTO ai(s) VALUES(new.v); END;"
    "CREATE TRIGGER log_rec AFTER INSERT ON log WHEN new.tag = 'again' AND new.v < 12 BEGIN"
    "  INSERT INTO log(tag, v) VALUES('again', new.v + 1); END;"
    "CREATE TRIGGER ch2_ins BEFORE INSERT ON ch2 WHEN new.b = 'q' BEGIN"
    "  SELECT RAISE(ROLLBACK, 'rolled back'); END;"
    "CREATE TRIGGER ch2_abort BEFORE INSERT ON ch2 WHEN new.b = 'zz' BEGIN"
    "  SELECT RAISE(ABORT, 'zz'); END;"
    "CREATE TRIGGER vw_ins INSTEAD OF INSERT ON vw BEGIN"
    "  INSERT INTO log(tag, v) VALUES('vw', new.b); END;"
    "CREATE TRIGGER pa_upd AFTER UPDATE ON pa BEGIN"
    "  INSERT INTO log(tag, v) VALUES('pa', new.name); END;"
    "CREATE TRIGGER ch_ins AFTER INSERT ON ch BEGIN"
    "  INSERT INTO ai(s) VALUES(new.pname); END;", 0, 0, 0);
  /* Functions in a CHECK constraint and a generated column are called
  ** with OP_PureFunc. */
  registerFuncs(db);
  sqlite3_exec(db,
    "CREATE TABLE chk(x, y AS (tag(x, 'g')), CHECK(half(x) < 50));"
    "INSERT INTO chk(x) VALUES(1), (2.5), (-7);", 0, 0, 0);
}

static void hashFiles(const char *zDir){
  int i;
  static const char *az[] = { "main.db", "auxdb.db" };
  for(i=0; i<2; i++){
    char zPath[512];
    i64 n;
    unsigned char *a;
    sqlite3_snprintf(sizeof(zPath), zPath, "%s/%s", zDir, az[i]);
    a = readFile(zPath, &n);
    printf("hash %d %lld %016llx\n", i==0 ? 0 : 2, n, a ? fnv(a, n) : 0);
    free(a);
  }
}

/* True if the two statements have the same program (OP_Init and OP_Once
** keep a counter in P1 as they run). */
static int sameProgram(sqlite3_stmt *pA, sqlite3_stmt *pB){
  Vdbe *a = (Vdbe*)pA, *b = (Vdbe*)pB;
  int i;
  if( a->nOp!=b->nOp ) return 0;
  for(i=0; i<a->nOp; i++){
    VdbeOp *x = &a->aOp[i], *y = &b->aOp[i];
    if( x->opcode!=y->opcode || x->p2!=y->p2
     || (x->p1!=y->p1 && x->opcode!=OP_Init && x->opcode!=OP_Once) || x->p3!=y->p3
     || x->p5!=y->p5 || x->p4type!=y->p4type ){
      fprintf(stderr, "op %d: %d %d %d %d %d vs %d %d %d %d %d\n", i, x->opcode, x->p1, x->p2, x->p3, x->p5, y->opcode, y->p1, y->p2, y->p3, y->p5);
      return 0;
    }
  }
  return 1;
}

/* Each scenario starts with these statements (savepoint nesting and
** release, AUTOINCREMENT after deleting the newest rows).  A leading '+'
** holds the statement part-way through; "-" releases the held statement. */
static const char *azScript[] = {
  "BEGIN", "SAVEPOINT s1", "INSERT INTO w VALUES(?1, ?2)", "RELEASE s1",
  "SAVEPOINT s1", "INSERT INTO t1(b,c,d,e) VALUES(?1,?2,?3,?4)",
  "SAVEPOINT s1", "INSERT INTO w VALUES(?1, ?2)", "ROLLBACK TO s1",
  "RELEASE s1", "ROLLBACK TO s1", "RELEASE s1", "COMMIT",
  "SAVEPOINT s1", "INSERT INTO aux.ax(q) VALUES(?1)", "SAVEPOINT s2",
  "INSERT INTO t1(b,c,d,e) VALUES(?1,?2,?3,?4)", "ROLLBACK TO s1",
  "RELEASE s1",
  "SAVEPOINT s1", "INSERT INTO aux.ax(q) VALUES(?1)", "SAVEPOINT s2",
  "INSERT INTO t1(b,c,d,e) VALUES(?1,?2,?3,?4)", "ROLLBACK TO s2",
  "SAVEPOINT s2", "+UPDATE t1 SET c = c + 1 WHERE a < ?1 RETURNING a, c",
  "RELEASE s2", "ROLLBACK TO s2", "RELEASE s1",
  "INSERT INTO ai(s) VALUES(?1)", "INSERT INTO ai(s) VALUES(?1)",
  "DELETE FROM ai WHERE id > 3", "INSERT INTO ai(s) VALUES(?1)",
  "SELECT id, s FROM ai WHERE id > ?1",
  /* A deferred foreign key: violated at COMMIT, then mended in a
  ** savepoint that is rolled back. */
  "-", "ROLLBACK", "BEGIN", "INSERT INTO ch2 VALUES(?1, ?2)", "COMMIT", "ROLLBACK",
  "BEGIN", "SAVEPOINT s1", "INSERT INTO ch2 VALUES(?1, ?2)", "ROLLBACK TO s1",
  "RELEASE s1", "COMMIT",
  "INSERT INTO t1 VALUES(?1,?2,?3,?4,?5,?6)", "DELETE FROM pa WHERE id = ?1",
  /* A violation from before a savepoint survives ROLLBACK TO; one made by
  ** a statement that fails is undone with the statement. */
  "-", "ROLLBACK", "BEGIN", "INSERT INTO ch2 VALUES(99, 'z')", "SAVEPOINT s1",
  "ROLLBACK TO s1",
  "RELEASE s1", "COMMIT", "ROLLBACK",
  "BEGIN", "INSERT INTO ch2 VALUES(98, 'a'), (97, 'zz')", "COMMIT",
};
#define NSCRIPT (int)(sizeof(azScript)/sizeof(azScript[0]))

/* The statement left part-way through, or -1. */
static int iHeld = -1;

/* Rows of an execution after the first MAXROW are not printed but counted
** and hashed (FNV-1a over the lines they would have printed). */
#define MAXROW 40
static int nRow = 0;
static u64 rowHash = 0;
static char zRow[60000];
static int nZRow = 0;
static void rowAppend(const char *zFmt, ...){
  va_list ap;
  va_start(ap, zFmt);
  nZRow += vsnprintf(&zRow[nZRow], sizeof(zRow)-nZRow, zFmt, ap);
  va_end(ap);
}
static void rowHex(const unsigned char *a, int n){
  int i;
  if( n==0 ) rowAppend("-");
  for(i=0; i<n; i++) rowAppend("%02x", a[i]);
}

/* One sqlite3_step, printing a row, "done" or the error.  True for a row.
** With bCount, rows past MAXROW are counted and hashed. */
static int stepOnce(sqlite3 *db, sqlite3_stmt *p, int bCount){
  int j, rc = sqlite3_step(p);
  if( rc==SQLITE_ROW ){
    Vdbe *v = (Vdbe*)p;
    nZRow = 0;
    rowAppend("row");
    for(j=0; j<v->nResColumn; j++){
      Mem *pM = &v->pResultRow[j];
      int f = pM->flags & 0x0c3f;
      rowAppend(" [%x", f);
      if( f & (MEM_Int|MEM_IntReal) ) rowAppend(" i%lld", pM->u.i);
      if( f & MEM_Real ){ u64 x; memcpy(&x, &pM->u.r, 8); rowAppend(" r%016llx", x); }
      if( f & (MEM_Str|MEM_Blob) ){ rowAppend(" z"); rowHex((u8*)pM->z, pM->n); }
      if( f & MEM_Str ) rowAppend(" e%d", pM->enc);
      if( f & MEM_Zero ) rowAppend(" n%d", pM->u.nZero);
      rowAppend("]");
    }
    rowAppend("\n");
    if( bCount && nRow>=MAXROW ){
      int i;
      if( nRow==MAXROW ) rowHash = 0xcbf29ce484222325ULL;
      for(i=0; i<nZRow; i++){ rowHash ^= (u8)zRow[i]; rowHash *= 0x100000001b3ULL; }
    }else{
      fputs(zRow, stdout);
    }
    if( bCount ) nRow++;
    return 1;
  }
  if( bCount && nRow>MAXROW ){
    printf("rows %d %016llx\n", nRow - MAXROW, rowHash);
  }
  if( rc==SQLITE_DONE ){
    printf("done\n");
  }else{
    const char *z = sqlite3_errmsg(db);
    printf("error %d ", rc); hexz(z); printf("\n");
  }
  return 0;
}

/* The statement counters since the last report (which resets them). */
static void printStatus(sqlite3_stmt *p){
  printf("status %d %d %d %d %d\n",
    sqlite3_stmt_status(p, SQLITE_STMTSTATUS_FULLSCAN_STEP, 1),
    sqlite3_stmt_status(p, SQLITE_STMTSTATUS_AUTOINDEX, 1),
    sqlite3_stmt_status(p, SQLITE_STMTSTATUS_VM_STEP, 1),
    sqlite3_stmt_status(p, SQLITE_STMTSTATUS_FILTER_MISS, 1),
    sqlite3_stmt_status(p, SQLITE_STMTSTATUS_FILTER_HIT, 1));
}

/* Reset the held statement. */
static void releaseHeld(sqlite3 *db, sqlite3_stmt **ap){
  printf("release\n");
  printStatus(ap[iHeld]);
  sqlite3_reset(ap[iHeld]);
  printf("state %lld %lld %lld %d\n", (i64)sqlite3_changes64(db),
         (i64)sqlite3_total_changes64(db), (i64)sqlite3_last_insert_rowid(db),
         sqlite3_get_autocommit(db));
  iHeld = -1;
}

static void scenario(const char *zDir, int iScen){
  static const char *azEnc[] = { "UTF-8", "UTF-16le", "UTF-16be" };
  static const int aPgsz[] = { 512, 1024, 4096 };
  static const char *azAv[] = { "NONE", "FULL", "INCREMENTAL" };
  int enc = iScen % 3, pgsz = aPgsz[(iScen/3)%3], av = (iScen/2)%3;
  char zMain[512], zAux[512], zSql[600];
  sqlite3 *db;
  sqlite3_stmt *apStmt[NTMPL];
  int i, k, nW = 0;

  sqlite3_snprintf(sizeof(zMain), zMain, "%s/main.db", zDir);
  sqlite3_snprintf(sizeof(zAux), zAux, "%s/auxdb.db", zDir);
  unlink(zMain); unlink(zAux);
  /* Build both files, then reopen so that nothing is cached. */
  sqlite3_open(zMain, &db);
  sqlite3_snprintf(sizeof(zSql), zSql,
    "PRAGMA encoding='%s'; PRAGMA page_size=%d; PRAGMA auto_vacuum=%s;",
    azEnc[enc], pgsz, azAv[av]);
  sqlite3_exec(db, zSql, 0, 0, 0);
  build(db, 30 + rndN(80));
  sqlite3_close(db);
  sqlite3_open(zAux, &db);
  sqlite3_snprintf(sizeof(zSql), zSql, "PRAGMA encoding='%s'; PRAGMA page_size=%d;",
                   azEnc[enc], pgsz);
  sqlite3_exec(db, zSql, 0, 0, 0);
  sqlite3_exec(db, "CREATE TABLE ax(p INTEGER PRIMARY KEY, q TEXT);"
                   "CREATE INDEX axq ON ax(q);"
                   "INSERT INTO ax(q) VALUES('a'),('b'),('kiwi'),('m');", 0, 0, 0);
  sqlite3_close(db);

  printf("scenario %d %d %d %d\n", iScen, enc+1, pgsz, av);
  for(i=0; i<2; i++){
    i64 n; unsigned char *a = readFile(i==0 ? zMain : zAux, &n);
    printf("file %d ", i==0 ? 0 : 2); hex(a, (int)n); printf("\n");
    free(a);
  }
  sqlite3_open(zMain, &db);
  registerFuncs(db);
  sqlite3_exec(db, "PRAGMA foreign_keys=ON", 0, 0, 0);
  if( iScen%4==3 ){
    /* Triggers may fire themselves; nesting is limited to 8. */
    sqlite3_exec(db, "PRAGMA recursive_triggers=ON", 0, 0, 0);
    sqlite3_limit(db, SQLITE_LIMIT_TRIGGER_DEPTH, 8);
    printf("tdepth 8\n");
  }
  if( iScen & 1 ){
    /* A sorter memory threshold of a page or two, so sorts spill. */
    sqlite3_exec(db, "PRAGMA cache_size=-1", 0, 0, 0);
    printf("cache -1\n");
  }
  sqlite3_snprintf(sizeof(zSql), zSql, "ATTACH '%s' AS aux", zAux);
  sqlite3_exec(db, zSql, 0, 0, 0);
  for(k=0; k<NTMPL; k++){
    apStmt[k] = 0;
    nW += aTmpl[k].w;
    printf("stmt %d ", k); hexz(aTmpl[k].zSql); printf("\n");
    if( sqlite3_prepare_v2(db, aTmpl[k].zSql, -1, &apStmt[k], 0)!=SQLITE_OK ){
      printf("prepare error %s\n", sqlite3_errmsg(db));
      apStmt[k] = 0;
      continue;
    }
    if( !printProgram(apStmt[k]) ){
      sqlite3_finalize(apStmt[k]);
      apStmt[k] = 0;
    }
  }
  for(i=0; i<3; i++){
    Db *pDb = &db->aDb[i];
    if( i==1 || pDb->pSchema==0 ) continue;
    printf("schema %d %d %d %d\n", i, pDb->pSchema->schema_cookie,
           pDb->pSchema->iGeneration, pDb->pSchema->file_format);
  }
  iHeld = -1;
  for(i=0; i<300; i++){
    int r = rndN(nW), j, rc, nVar, x = rndN(16);
    sqlite3_stmt *p;
    for(k=0; r>=aTmpl[k].w; k++) r -= aTmpl[k].w;
    if( i<NSCRIPT && azScript[i][0]=='-' ){
      if( iHeld>=0 ) releaseHeld(db, apStmt);
      continue;
    }
    if( i<NSCRIPT ){
      const char *z = azScript[i];
      x = z[0]=='+' ? 0 : 15;
      if( z[0]=='+' ) z++;
      for(k=0; strcmp(aTmpl[k].zSql, z); k++){}
    }else if( iHeld<0 && x<2 && rndN(2)==0 ){
      /* Half the held statements are writers that return rows. */
      int n = 0, aRet[8];
      for(j=0; j<NTMPL && n<8; j++) if( strstr(aTmpl[j].zSql, "RETURNING") ) aRet[n++] = j;
      k = aRet[rndN(n)];
    }
    p = apStmt[k];
    if( iHeld>=0 && x<3 ){
      /* Step the held statement once more. */
      printf("more\n");
      if( stepOnce(db, apStmt[iHeld], 0) ) continue;
      releaseHeld(db, apStmt);
      continue;
    }
    if( iHeld>=0 && (x==3 || k==iHeld) ){
      releaseHeld(db, apStmt);
      if( x==3 ) continue;
    }
    if( p==0 ) continue;
    if( sqlite3_expired(p) ){
      /* sqlite3_step would prepare it again with the bound values in
      ** hand (they can become constants in the new program).  Prepare it
      ** without them instead, which gives the program printed above. */
      sqlite3_stmt *pNew = 0;
      sqlite3_prepare_v2(db, aTmpl[k].zSql, -1, &pNew, 0);
      if( !sameProgram(p, pNew) ){
        fprintf(stderr, "statement %d prepared differently\n", k);
        exit(1);
      }
      sqlite3_finalize(p);
      apStmt[k] = p = pNew;
      printf("reprepare %d\n", k);
    }
    printf("%s %d", (iHeld<0 && x<2) ? "hold" : "exec", k);
    nVar = sqlite3_bind_parameter_count(p);
    for(j=1; j<=nVar; j++){
      const char *zK = aTmpl[k].zKinds;
      bindRandom(p, j, j<=(int)strlen(zK) ? zK[j-1]-'0' : 0);
    }
    /* Binding a parameter the query planner looked at (Vdbe.expmask)
    ** expires the statement, and sqlite3_step would prepare it again with
    ** the value as a constant.  Run the program printed above instead. */
    ((Vdbe*)p)->expired = 0;
    printf("\n");
    if( iHeld<0 && x<2 ){
      /* Leave the statement part-way through while others run. */
      if( stepOnce(db, p, 0) ){ iHeld = k; continue; }
      iHeld = k;
      releaseHeld(db, apStmt);
      continue;
    }
    nRow = 0;
    while( stepOnce(db, p, 1) ){}
    printStatus(p);
    sqlite3_reset(p);
    printf("state %lld %lld %lld %d\n", (i64)sqlite3_changes64(db),
           (i64)sqlite3_total_changes64(db), (i64)sqlite3_last_insert_rowid(db),
           sqlite3_get_autocommit(db));
    if( sqlite3_get_autocommit(db) ) hashFiles(zDir);
    {
      /* Debugging aid: VDG_STOP=N stops after execution N, keeping the files. */
      static int nExec = 0;
      const char *zStop = getenv("VDG_STOP");
      if( zStop && atoi(zStop)==++nExec ){ fflush(stdout); exit(0); }
    }
  }
  if( iHeld>=0 ) releaseHeld(db, apStmt);
  for(k=0; k<NTMPL; k++) sqlite3_finalize(apStmt[k]);
  sqlite3_close(db);
}

int main(int argc, char **argv){
  int i;
  if( argc!=2 ){ fprintf(stderr, "usage: %s WORKDIR\n", argv[0]); return 1; }
  /* Sorters spill after two pages of records (with a small cache). */
  sqlite3_config(SQLITE_CONFIG_PMASZ, 2);
  printf("pmasz 2\n");
  sqlite3_test_control(SQLITE_TESTCTRL_PRNG_SEED, 0x5eed, 0);
  for(i=0; i<14; i++) scenario(argv[1], i);
  return 0;
}
