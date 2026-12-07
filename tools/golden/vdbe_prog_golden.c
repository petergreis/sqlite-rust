/*
** Golden data for building and listing VDBE programs (the program half of
** vdbeaux.c, and the opcode table from opcodes.h / opcodes.c).
**
** Built against the SQLite amalgamation (#include "sqlite3.c") with
** SQLITE_ENABLE_EXPLAIN_COMMENTS, as the sqlite3 shell is.
**
** Part 1: every opcode's number, name, synopsis and property bits.
**
** Part 2: random programs.  Each is built by a random sequence of calls
** to the program-building API (sqlite3VdbeAddOp*, labels, JumpHere,
** ChangeP*, ChangeToNoop, comments, AddOpList, Explain, function calls,
** every kind of P4 operand, trigger subprograms built the same way and
** finished with sqlite3VdbeTakeOpArray, ...).  Every call is printed with
** what it returned, so the Rust test can make the same calls.  Then the
** labels are resolved (resolveP2Values) and the program is printed: its
** flags, sqlite3VdbePrintOp for each instruction, the EXPLAIN listing
** (main program then subprograms, as sqlite3VdbeList walks them with
** sqlite3VdbeNextOpcode, sqlite3VdbeDisplayP4 and
** sqlite3VdbeDisplayComment), and the EXPLAIN QUERY PLAN listing with and
** without SQLITE_TriggerEQP.
**
** Usage: vdbe_prog_golden > vdbe_prog.txt
*/
#define SQLITE_ENABLE_EXPLAIN_COMMENTS 1
#include "sqlite3.c"

static unsigned long long rngState = 0x0badc0ffee123457ULL;
static unsigned rnd(void){
  rngState ^= rngState << 13; rngState ^= rngState >> 7; rngState ^= rngState << 17;
  return (unsigned)(rngState >> 11);
}
static unsigned rndN(unsigned n){ return rnd() % n; }
static int rndSmall(void){
  switch( rndN(6) ){
    case 0: return 0;
    case 1: return 1;
    case 2: return (int)rndN(10);
    case 3: return (int)rndN(1000);
    case 4: return -(int)rndN(100);
    default: return (int)rnd() - (int)rnd();
  }
}

static sqlite3 *db;

static void hex(const unsigned char *a, int n){
  int i;
  if( a==0 ){ printf("N"); return; }
  if( n==0 ) printf("-");
  for(i=0; i<n; i++) printf("%02x", a[i]);
}
static void hexz(const char *z){
  if( z==0 ) printf("N"); else hex((const unsigned char*)z, (int)strlen(z));
}

/* ------------------------------------------------------------------ */
/* Pools of P4 objects (printed once, referred to by index)            */
/* ------------------------------------------------------------------ */

#define NCOLL 7
static CollSeq aColl[NCOLL];
#define NFUNC 6
static FuncDef aFunc[NFUNC];

static void buildPools(void){
  static const char *azColl[NCOLL] = { "BINARY", "NOCASE", "RTRIM", "x",
    "a_collation_with_a_long_name", "", "nocase" };
  static const char *azFunc[NFUNC] = { "substr", "count", "my_function", "f",
    "", "json_extract" };
  static const int anArg[NFUNC] = { 3, 0, -1, 1, 2, 32767 };
  int i;
  for(i=0; i<NCOLL; i++){
    aColl[i].zName = (char*)azColl[i];
    aColl[i].enc = (u8)(1 + i%3);
    printf("coll %d ", i); hexz(azColl[i]); printf(" %d\n", aColl[i].enc);
  }
  for(i=0; i<NFUNC; i++){
    aFunc[i].zName = azFunc[i];
    aFunc[i].nArg = (i16)anArg[i];
    aFunc[i].funcFlags = 0;
    printf("func %d ", i); hexz(azFunc[i]); printf(" %d\n", anArg[i]);
  }
}

static const char *azWord[] = { "", "x", "hello world", "t1", "SELECT * FROM t",
  "r[1]", "%d %s", "caf\xc3\xa9", "a very long string that goes on and on past "
  "the thirteen characters of the column", "P4", "\t\n" };
#define NWORD (int)(sizeof(azWord)/sizeof(azWord[0]))

/* Opcodes whose synopsis reads P4 as an integer ("@P4"): their P4 must be
** an integer or unused, or C would print pointer bits. */
static int intP4Only(int op){
  const char *z = sqlite3OpcodeName(op);
  z += strlen(z)+1;
  return strstr(z, "@P4")!=0;
}

/* ------------------------------------------------------------------ */
/* A program under construction                                        */
/* ------------------------------------------------------------------ */

typedef struct Prog Prog;
struct Prog {
  Parse sParse;
  Vdbe *v;
  int nLabel;            /* Labels made */
  int aResolved[400];    /* True if label i (0-based) has been resolved */
  int nSub;              /* Subprograms it may refer to */
};

static SubProgram *apSub[8];
static int nSubAll;

/* A random P4 operand.  Prints its description; returns the P4 type and
** sets *pp to the pointer (or int) to pass. */
static int randomP4(Prog *p, int intOnly, void **pp, int *pInt){
  int k = intOnly ? (int)rndN(2) : (int)rndN(14);
  *pp = 0; *pInt = 0;
  switch( k ){
    case 0: printf(" none"); return P4_NOTUSED;
    case 1: *pInt = rndSmall(); printf(" int %d", *pInt); return P4_INT32;
    case 2: {   /* static string */
      const char *z = azWord[rndN(NWORD)];
      *pp = (void*)z; printf(" str "); hexz(z); printf(" -1"); return P4_STATIC;
    }
    case 3: {   /* dynamic string */
      const char *z = azWord[rndN(NWORD)];
      *pp = sqlite3DbStrDup(db, z); printf(" str "); hexz(z); printf(" -1");
      return P4_DYNAMIC;
    }
    case 4: {   /* transient copy, n==0 (up to the NUL) or n>0 bytes */
      static char buf[32];
      int n = (int)rndN(12), i;
      for(i=0; i<12; i++) buf[i] = "ab\0cd ef\0gh"[i];
      *pp = buf; printf(" str "); hex((unsigned char*)buf, 12); printf(" %d", n);
      return n;
    }
    case 5: {   /* NULL string */
      int n = rndN(2) ? P4_DYNAMIC : 0;
      printf(" nullstr %d", n);
      return n;
    }
    case 6: {
      int i = rndN(NCOLL);
      *pp = &aColl[i]; printf(" coll %d", i); return P4_COLLSEQ;
    }
    case 7: {
      int i = rndN(NFUNC);
      *pp = &aFunc[i]; printf(" func %d", i); return P4_FUNCDEF;
    }
    case 8: {
      int nKey = rndN(5), nX = rndN(2), i;
      KeyInfo *pKI = sqlite3KeyInfoAlloc(db, nKey, nX);
      printf(" keyinfo %d %d", nKey, nX);
      for(i=0; i<nKey+nX; i++){
        int c = (int)rndN(NCOLL+1) - 1;
        pKI->aColl[i] = c<0 ? 0 : &aColl[c];
        pKI->aSortFlags[i] = (u8)rndN(4);
        printf(" %d:%d", c, pKI->aSortFlags[i]);
      }
      *pp = pKI; return P4_KEYINFO;
    }
    case 9: {
      sqlite3_value *pVal = sqlite3ValueNew(db);
      switch( rndN(5) ){
        case 0: { i64 x = (i64)rnd()*(i64)rnd() - (i64)rnd();
          sqlite3VdbeMemSetInt64(pVal, x); printf(" mem int %lld", x); break; }
        case 1: { double r = ((double)(int)rnd())/((double)rndN(1000)+1.0);
          u64 b; if( rndN(5)==0 ) r = 1e300*1e10*(rndN(2)?1:-1);
          sqlite3VdbeMemSetDouble(pVal, r); memcpy(&b,&r,8);
          printf(" mem real %016llx", b); break; }
        case 2: { const char *z = azWord[rndN(NWORD)];
          sqlite3VdbeMemSetStr(pVal, z, -1, SQLITE_UTF8, SQLITE_TRANSIENT);
          printf(" mem text "); hexz(z); break; }
        case 3: printf(" mem null"); break;
        default: sqlite3VdbeMemSetStr(pVal, "ab", 2, 0, SQLITE_TRANSIENT);
          printf(" mem blob"); break;
      }
      *pp = pVal; return P4_MEM;
    }
    case 10: {
      int n = rndN(4), i;
      u32 *ai = sqlite3DbMallocRaw(db, (n+1)*sizeof(u32));
      ai[0] = n;
      printf(" intarray %d", n);
      for(i=1; i<=n; i++){ ai[i] = rnd(); printf(" %u", ai[i]); }
      *pp = ai; return P4_INTARRAY;
    }
    case 11: {
      if( p->nSub==0 ){ printf(" none"); return P4_NOTUSED; }
      { int i = rndN(p->nSub); *pp = apSub[i]; printf(" sub %d", i); }
      return P4_SUBPROGRAM;
    }
    case 12: {
      SubrtnSig *pSig = sqlite3DbMallocZero(db, sizeof(*pSig));
      const char *z = rndN(2) ? "ABCDE" : "";
      pSig->selId = rndSmall();
      pSig->zAff = sqlite3DbStrDup(db, z);
      printf(" sig %d ", pSig->selId); hexz(z);
      *pp = pSig; return P4_SUBRTNSIG;
    }
    default: { *pInt = rndSmall(); printf(" int %d", *pInt); return P4_INT32; }
  }
}

static void callChangeP4(Prog *p, int addr, int intOnly){
  void *pp; int iv, t;
  t = randomP4(p, intOnly, &pp, &iv);
  if( t==P4_INT32 ){
    sqlite3VdbeChangeP4(p->v, addr, SQLITE_INT_TO_PTR(iv), P4_INT32);
  }else{
    sqlite3VdbeChangeP4(p->v, addr, (const char*)pp, t);
  }
}

/* Any opcode, but a fifth of the time one that resolveP2Values() treats
** specially (or the OP_Integer that comes before an OP_VFilter). */
static int randomOpcode(void){
  static const int aSpecial[] = { OP_Transaction, OP_AutoCommit, OP_Savepoint,
    OP_Checkpoint, OP_Vacuum, OP_JournalMode, OP_VUpdate, OP_VFilter,
    OP_Integer, OP_Transaction };
  if( rndN(5)==0 ) return aSpecial[rndN(10)];
  return (int)rndN(191);
}

/* A P2 value: a label (if the opcode jumps) or an address-like number. */
static int randomP2(Prog *p, int op){
  if( op==OP_Transaction ) return (int)rndN(2);   /* read or write */
  if( (sqlite3OpcodeProperty[op] & OPFLG_JUMP) && p->nLabel>0 && rndN(2) ){
    return -1 - (int)rndN(p->nLabel);
  }
  return (int)rndN(50);
}

static void step(Prog *p){
  Vdbe *v = p->v;
  int k = rndN(30);
  int addr, op;
  switch( k ){
    case 0: case 1: case 2: case 3: {
      int p1 = rndSmall(), p2, p3 = rndSmall();
      op = randomOpcode(); p2 = randomP2(p, op);
      addr = sqlite3VdbeAddOp3(v, op, p1, p2, p3);
      printf("add3 %d %d %d %d = %d\n", op, p1, p2, p3, addr);
      break;
    }
    case 4: {
      int p1 = rndSmall(), p2, p3 = rndSmall(), p4 = rndSmall();
      op = randomOpcode(); p2 = randomP2(p, op);
      addr = sqlite3VdbeAddOp4Int(v, op, p1, p2, p3, p4);
      printf("add4int %d %d %d %d %d = %d\n", op, p1, p2, p3, p4, addr);
      break;
    }
    case 5: case 6: {
      int p1 = rndSmall(), p2, p3 = rndSmall(), t, iv; void *pp;
      op = randomOpcode(); p2 = randomP2(p, op);
      printf("add4 %d %d %d %d", op, p1, p2, p3);
      t = randomP4(p, intP4Only(op), &pp, &iv);
      if( t==P4_INT32 ) pp = SQLITE_INT_TO_PTR(iv);
      addr = sqlite3VdbeAddOp4(v, op, p1, p2, p3, (const char*)pp, t);
      printf(" = %d\n", addr);
      break;
    }
    case 7: {
      int x = sqlite3VdbeMakeLabel(&p->sParse);
      p->nLabel++;
      printf("label = %d\n", x);
      break;
    }
    case 8: {
      int i;
      if( p->nLabel==0 ) break;
      i = rndN(p->nLabel);
      if( p->aResolved[i] ) break;
      p->aResolved[i] = 1;
      sqlite3VdbeResolveLabel(v, -1-i);
      printf("resolve %d\n", -1-i);
      break;
    }
    case 9: {
      addr = rndN(v->nOp);
      sqlite3VdbeJumpHere(v, addr);
      printf("jumphere %d\n", addr);
      break;
    }
    case 10: {
      int which = rndN(5), val = rndSmall();
      addr = rndN(v->nOp);
      if( which==0 ){
        if( addr==0 ) break;          /* keep the OP_Init */
        op = randomOpcode();
        /* Keep jump labels where resolveP2Values can find them. */
        if( v->aOp[addr].p2<0 && !(sqlite3OpcodeProperty[op] & OPFLG_JUMP) ) break;
        /* ... and integer-only P4 synopses away from pointer operands. */
        if( intP4Only(op) && v->aOp[addr].p4type!=P4_INT32 && v->aOp[addr].p4.p!=0 ) break;
        sqlite3VdbeChangeOpcode(v, addr, (u8)op);
        printf("changeop %d %d\n", addr, op);
      }else if( which==1 ){
        sqlite3VdbeChangeP1(v, addr, val); printf("change1 %d %d\n", addr, val);
      }else if( which==2 ){
        val = (int)rndN(100);
        sqlite3VdbeChangeP2(v, addr, val); printf("change2 %d %d\n", addr, val);
      }else if( which==3 ){
        sqlite3VdbeChangeP3(v, addr, val); printf("change3 %d %d\n", addr, val);
      }else{
        val = (int)rndN(3)==0 ? (int)rndN(0x10000) : (int)rndN(4);
        sqlite3VdbeChangeP5(v, (u16)val); printf("change5 %d\n", val);
      }
      break;
    }
    case 11: {
      int rc;
      addr = rndN(v->nOp);
      if( addr==0 ) break;            /* keep the OP_Init */
      rc = sqlite3VdbeChangeToNoop(v, addr);
      printf("tonoop %d = %d\n", addr, rc);
      break;
    }
    case 12: {
      int rc;
      op = rndN(2) ? v->aOp[v->nOp-1].opcode : randomOpcode();
      if( v->nOp==1 && op==OP_Init ) break;
      rc = sqlite3VdbeDeletePriorOpcode(v, (u8)op);
      printf("delprior %d = %d\n", op, rc);
      break;
    }
    case 13: {
      const char *z = azWord[rndN(NWORD)];
      sqlite3VdbeComment(v, "%s", z);
      printf("comment "); hexz(z); printf("\n");
      break;
    }
    case 14: {
      const char *z = azWord[rndN(NWORD)];
      sqlite3VdbeNoopComment(v, "%s", z);
      printf("noopcomment "); hexz(z); printf("\n");
      break;
    }
    case 15: {
      int r = rndN(20), w = rndN(4);
      if( w==0 ){
        i64 x = (i64)rnd()*(i64)rnd()*(rndN(2)?1:-1);
        addr = sqlite3VdbeAddInt64(v, r, x); printf("int64 %d %lld = %d\n", r, x, addr);
      }else if( w==1 ){
        double d = ((double)(int)rnd())/7.0; u64 b; memcpy(&b,&d,8);
        addr = sqlite3VdbeAddDouble(v, r, d); printf("double %d %016llx = %d\n", r, b, addr);
      }else if( w==2 ){
        int t = randomP2(p, OP_Goto);
        addr = sqlite3VdbeGoto(v, t); printf("goto %d = %d\n", t, addr);
      }else{
        const char *z = azWord[rndN(NWORD)];
        addr = sqlite3VdbeLoadString(v, r, z);
        printf("loadstring %d ", r); hexz(z); printf(" = %d\n", addr);
      }
      break;
    }
    case 16: {
      /* MultiLoad with up to three values */
      int n = rndN(4), r = rndN(10), i, rr = rndN(2);
      int ai[3]; const char *az[3]; char zT[5];
      for(i=0; i<n; i++){
        zT[i] = rndN(2) ? 's' : 'i';
        ai[i] = rndSmall();
        az[i] = rndN(4)==0 ? 0 : azWord[rndN(NWORD)];
      }
      zT[n] = rr ? 0 : 'X'; zT[n+1] = 0;
      printf("multiload %d %d", r, rr);
      for(i=0; i<n; i++){
        if( zT[i]=='s' ){ printf(" s:"); hexz(az[i]); }
        else printf(" i:%d", ai[i]);
      }
      printf("\n");
      /* Pass exactly the arguments the type string asks for. */
#define A(i) (zT[i]=='s' ? (void*)az[i] : SQLITE_INT_TO_PTR(ai[i]))
      if( n==0 ) sqlite3VdbeMultiLoad(v, r, zT);
      else if( n==1 ){
        if( zT[0]=='s' ) sqlite3VdbeMultiLoad(v, r, zT, az[0]);
        else sqlite3VdbeMultiLoad(v, r, zT, ai[0]);
      }else{
        /* two or three: call with each combination of argument types */
        char t0 = zT[0], t1 = zT[1], t2 = n>2 ? zT[2] : 0;
        if( n==2 ){
          if( t0=='s' && t1=='s' ) sqlite3VdbeMultiLoad(v, r, zT, az[0], az[1]);
          else if( t0=='s' ) sqlite3VdbeMultiLoad(v, r, zT, az[0], ai[1]);
          else if( t1=='s' ) sqlite3VdbeMultiLoad(v, r, zT, ai[0], az[1]);
          else sqlite3VdbeMultiLoad(v, r, zT, ai[0], ai[1]);
        }else{
          if( t0=='s' && t1=='s' && t2=='s' ) sqlite3VdbeMultiLoad(v, r, zT, az[0], az[1], az[2]);
          else if( t0=='s' && t1=='s' ) sqlite3VdbeMultiLoad(v, r, zT, az[0], az[1], ai[2]);
          else if( t0=='s' && t2=='s' ) sqlite3VdbeMultiLoad(v, r, zT, az[0], ai[1], az[2]);
          else if( t1=='s' && t2=='s' ) sqlite3VdbeMultiLoad(v, r, zT, ai[0], az[1], az[2]);
          else if( t0=='s' ) sqlite3VdbeMultiLoad(v, r, zT, az[0], ai[1], ai[2]);
          else if( t1=='s' ) sqlite3VdbeMultiLoad(v, r, zT, ai[0], az[1], ai[2]);
          else if( t2=='s' ) sqlite3VdbeMultiLoad(v, r, zT, ai[0], ai[1], az[2]);
          else sqlite3VdbeMultiLoad(v, r, zT, ai[0], ai[1], ai[2]);
        }
      }
#undef A
      break;
    }
    case 17: {
      /* Only EXPLAIN QUERY PLAN (explain==2) gets OP_Explain opcodes. */
      if( rndN(3)==0 ){
        sqlite3VdbeExplainPop(&p->sParse);
        printf("explainpop\n");
      }else{
        int push = rndN(2);
        const char *z = azWord[rndN(NWORD)];
        addr = sqlite3VdbeExplain(&p->sParse, (u8)push, "%s", z);
        printf("explain %d ", push); hexz(z); printf(" = %d\n", addr);
      }
      break;
    }
    case 18: {
      VdbeOpList a[4];
      int n = 1 + rndN(4), i;
      printf("oplist");
      for(i=0; i<n; i++){
        a[i].opcode = (u8)randomOpcode();
        a[i].p1 = (signed char)(rndN(256)-128);
        a[i].p2 = (signed char)rndN(10);
        a[i].p3 = (signed char)(rndN(256)-128);
        printf(" %d:%d:%d:%d", a[i].opcode, a[i].p1, a[i].p2, a[i].p3);
      }
      addr = (int)(sqlite3VdbeAddOpList(v, n, a, 0) - v->aOp);
      printf(" = %d\n", addr);
      break;
    }
    case 19: {
      int r = rndN(10);
      sqlite3VdbeEndCoroutine(v, r);
      printf("endcoroutine %d\n", r);
      break;
    }
    case 20: {
      if( rndN(2) ){ sqlite3VdbeRunOnlyOnce(v); printf("runonlyonce\n"); }
      else{ sqlite3VdbeReusable(v); printf("reusable\n"); }
      break;
    }
    case 21: {
      int r = rndN(5);
      if( rndN(2) ){
        addr = sqlite3VdbeAddOp3(v, OP_Column, rndN(3), rndN(3), r);
        printf("add3 %d %d %d %d = %d\n", OP_Column, v->aOp[addr].p1, v->aOp[addr].p2, r, addr);
      }
      r = rndN(5);
      sqlite3VdbeTypeofColumn(v, r);
      printf("typeofcolumn %d\n", r);
      break;
    }
    case 22: {
      static const int aOnce[] = { OP_Once, OP_If, OP_FkIfZero };
      if( rndN(2) ){
        op = aOnce[rndN(3)];
        addr = sqlite3VdbeAddOp2(v, op, rndN(5), 0);
        printf("add3 %d %d 0 0 = %d\n", op, v->aOp[addr].p1, addr);
        sqlite3VdbeJumpHereOrPopInst(v, addr);
        printf("jumphereorpop %d\n", addr);
      }else if( v->nOp>2 ){
        addr = rndN(v->nOp-1);
        sqlite3VdbeJumpHereOrPopInst(v, addr);
        printf("jumphereorpop %d\n", addr);
      }
      break;
    }
    case 23: {
      int i = rndN(NFUNC), nArg = rndN(4), ctx = rndN(3)==0 ? (int)rndN(0x40) : 0;
      int p1 = rndN(8), p2 = rndN(20), p3 = rndN(20);
      addr = sqlite3VdbeAddFunctionCall(&p->sParse, p1, p2, p3, nArg, &aFunc[i], ctx);
      printf("funccall %d %d %d %d %d %d = %d\n", p1, p2, p3, nArg, i, ctx, addr);
      break;
    }
    case 24: {
      int iDb = rndN(2), w = rndN(2), p5 = w ? 0 : (int)rndN(4);
      const char *z = w ? azWord[rndN(NWORD)] : 0;
      sqlite3VdbeAddParseSchemaOp(v, iDb, z ? sqlite3DbStrDup(db, z) : 0, (u16)p5);
      printf("parseschema %d ", iDb); hexz(z); printf(" %d\n", p5);
      break;
    }
    case 25: {
      void *pp; int iv, t;
      if( v->aOp[v->nOp-1].p4type!=P4_NOTUSED ) break;
      printf("appendp4");
      t = randomP4(p, intP4Only(v->aOp[v->nOp-1].opcode), &pp, &iv);
      if( t==P4_INT32 || t>=0 || pp==0 ){ printf(" skip\n"); break; }
      sqlite3VdbeAppendP4(v, pp, t);
      printf("\n");
      break;
    }
    case 26: case 27: {
      addr = rndN(3)==0 ? -1 : (int)rndN(v->nOp);
      printf("changep4 %d", addr);
      callChangeP4(p, addr, intP4Only(v->aOp[addr<0 ? v->nOp-1 : addr].opcode));
      printf("\n");
      break;
    }
    default: {
      /* OP_Program with a subprogram */
      if( p->nSub==0 ) break;
      { int i = rndN(p->nSub);
        addr = sqlite3VdbeAddOp4(v, OP_Program, rndN(5), randomP2(p, OP_Program),
                                 rndN(30), (const char*)apSub[i], P4_SUBPROGRAM);
        printf("program %d %d %d %d = %d\n", v->aOp[addr].p1, v->aOp[addr].p2,
               v->aOp[addr].p3, i, addr);
      }
      break;
    }
  }
}

static void startProg(Prog *p, int nSub, int explain){
  memset(p, 0, sizeof(*p));
  sqlite3ParseObjectInit(&p->sParse, db);
  p->sParse.explain = (u8)explain;
  p->v = sqlite3GetVdbe(&p->sParse);
  p->nSub = nSub;
}

/* Resolve whatever labels are still unresolved. */
static void finishLabels(Prog *p){
  int i;
  for(i=0; i<p->nLabel; i++){
    if( !p->aResolved[i] ){
      p->aResolved[i] = 1;
      sqlite3VdbeResolveLabel(p->v, -1-i);
      printf("resolve %d\n", -1-i);
    }
  }
}

/* sqlite3VdbePrintOp, which only debug builds have, copied verbatim. */
static void printOp(FILE *pOut, int pc, VdbeOp *pOp){
  char *zP4;
  char *zCom;
  sqlite3 dummyDb;
  static const char *zFormat1 = "%4d %-13s %4d %4d %4d %-13s %.2X %s\n";
  if( pOut==0 ) pOut = stdout;
  sqlite3BeginBenignMalloc();
  dummyDb.mallocFailed = 1;
  zP4 = sqlite3VdbeDisplayP4(&dummyDb, pOp);
  zCom = sqlite3VdbeDisplayComment(0, pOp, zP4);
  fprintf(pOut, zFormat1, pc,
      sqlite3OpcodeName(pOp->opcode), pOp->p1, pOp->p2, pOp->p3,
      zP4 ? zP4 : "", pOp->p5,
      zCom ? zCom : ""
  );
  fflush(pOut);
  sqlite3_free(zP4);
  sqlite3_free(zCom);
  sqlite3EndBenignMalloc();
}

static void listProgram(Vdbe *v){
  int pc, i, rc, mode;
  Op *aOp;
  for(i=0; i<v->nOp; i++) printOp(stdout, i, &v->aOp[i]);
  for(mode=0; mode<3; mode++){
    /* mode 0: EXPLAIN; 1: EQP; 2: EQP with SQLITE_TriggerEQP */
    Mem sub;
    sqlite3VdbeMemInit(&sub, db, MEM_Null);
    pc = 0;
    printf("listing %d\n", mode);
    while( 1 ){
      char *zP4, *zCom;
      Op *pOp;
      rc = sqlite3VdbeNextOpcode(v, mode==1 ? 0 : &sub, mode>0, &pc, &i, &aOp);
      if( rc!=SQLITE_OK ) break;
      pOp = &aOp[i];
      zP4 = sqlite3VdbeDisplayP4(db, pOp);
      if( mode==0 ){
        zCom = sqlite3VdbeDisplayComment(db, pOp, zP4);
        printf("L %d %s %d %d %d ", i, sqlite3OpcodeName(pOp->opcode),
               pOp->p1, pOp->p2, pOp->p3);
        hexz(zP4); printf(" %d ", pOp->p5); hexz(zCom); printf("\n");
        sqlite3_free(zCom);
      }else{
        printf("Q %d %d %d ", pOp->p1, pOp->p2, pOp->p3); hexz(zP4); printf("\n");
      }
      sqlite3_free(zP4);
    }
    sqlite3VdbeMemRelease(&sub);
  }
}

int main(void){
  int iProg, i;
  sqlite3_open(":memory:", &db);

  /* Part 1: the opcode table */
  printf("mxjump %d\n", SQLITE_MX_JUMP_OPCODE);
  for(i=0; i<191; i++){
    const char *z = sqlite3OpcodeName(i);
    printf("opcode %d %s ", i, z); hexz(z+strlen(z)+1);
    printf(" %d\n", sqlite3OpcodeProperty[i]);
  }

  /* Part 2: programs */
  buildPools();
  for(iProg=0; iProg<300; iProg++){
    Prog *pMain = sqlite3_malloc(sizeof(Prog));
    int nSub = iProg<20 ? 0 : (int)rndN(4), nStep, explain = rndN(3);
    nSubAll = 0;
    printf("prog %d\n", iProg);
    for(i=0; i<nSub; i++){
      Prog *pSub = sqlite3_malloc(sizeof(Prog));
      int nOp, nMax = 0, j;
      SubProgram *pSP = sqlite3DbMallocZero(db, sizeof(SubProgram));
      int ex = rndN(3);
      startProg(pSub, i, ex);
      printf("sub %d %d\n", i, ex);
      nStep = 5 + rndN(40);
      for(j=0; j<nStep; j++) step(pSub);
      finishLabels(pSub);
      pSP->aOp = sqlite3VdbeTakeOpArray(pSub->v, &nOp, &nMax);
      pSP->nOp = nOp;
      pSP->nMem = rndN(10); pSP->nCsr = rndN(5);
      pSP->token = (void*)(intptr_t)(i+1);
      apSub[i] = pSP;
      printf("endsub %d %d %d\n", nOp, nMax, pSub->v->readOnly*2 + pSub->v->bIsReader);
      /* Leak the parser and Vdbe: the op array now belongs to pSP. */
    }
    startProg(pMain, nSub, explain);
    printf("main %d\n", explain);
    nStep = 10 + rndN(120);
    for(i=0; i<nStep; i++) step(pMain);
    finishLabels(pMain);
    {
      int nMax = rndN(3);
      Vdbe *v = pMain->v;
      printf("resolve2 %d", nMax);
      resolveP2Values(v, &nMax);
      printf(" = %d %d %d\n", nMax, v->readOnly, v->bIsReader);
      listProgram(v);
    }
  }
  sqlite3_close(db);
  return 0;
}
