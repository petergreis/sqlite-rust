/*
** Golden data for running VDBE programs (Phase 5 step 3a: the register,
** control-flow, arithmetic, comparison and logic opcodes).
**
** C compiles SELECT statements over bound parameters (no tables, no
** functions).  Each program is printed as it comes from the compiler, with
** the sizes sqlite3VdbeMakeReady used.  Then it is run with many sets of
** bound values; for each run the rows are printed register by register as
** OP_ResultRow left them (type bits, integer, real bits, bytes, encoding),
** or the error code and message.  The whole thing is done in a UTF-8, a
** UTF-16le and a UTF-16be database.
**
** Statements whose programs use an opcode that step 3a does not cover are
** reported as "skip" and not run.
**
** Built against the amalgamation (#include "sqlite3.c").
** Usage: vdbe_exec_golden > vdbe_exec.txt
*/
#include "sqlite3.c"

static unsigned long long rngState = 0x5eed5eedcafef00dULL;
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

/* The opcodes step 3a implements. */
static const char *azOk[] = {
  "Goto","Gosub","Return","InitCoroutine","EndCoroutine","Yield","HaltIfNull",
  "Halt","Integer","Int64","Real","String8","String","BeginSubrtn","Null",
  "SoftNull","Blob","Variable","Move","Copy","SCopy","IntCopy","ResultRow",
  "Concat","Add","Subtract","Multiply","Divide","Remainder","CollSeq","BitAnd",
  "BitOr","ShiftLeft","ShiftRight","AddImm","MustBeInt","RealAffinity","Cast",
  "Eq","Ne","Lt","Le","Gt","Ge","ElseEq","Permutation","Compare","Jump","And",
  "Or","IsTrue","Not","BitNot","Once","If","IfNot","IsNull","ZeroOrNull",
  "NotNull","Affinity","MakeRecord","MemMax","IfPos","OffsetLimit","IfNotZero",
  "DecrJumpZero","ClrSubtype","GetSubtype","SetSubtype","Init","Trace",
  "ReleaseReg","Noop","Explain","Abortable","CursorHint", 0
};
static int opOk(const Op *pOp){
  int i;
  const char *z = sqlite3OpcodeName(pOp->opcode);
  if( pOp->opcode==OP_IsType ) return pOp->p1<0;
  for(i=0; azOk[i]; i++) if( strcmp(azOk[i], z)==0 ) return 1;
  return 0;
}

/* ------------------------------------------------------------------ */
/* Values to bind                                                      */
/* ------------------------------------------------------------------ */
typedef struct Val Val;
struct Val { int eType; i64 i; double r; const char *z; int n; };
static Val aVal[200];
static int nVal;

static void buildValues(void){
  static const i64 aInt[] = { 0, 1, -1, 2, 3, 7, -7, 10, 63, 64, 65, -64, 255,
    1000000, 2147483647, 2147483648LL, -2147483648LL, 4294967296LL,
    9007199254740993LL, 0x7fffffffffffffffLL, -0x7fffffffffffffffLL-1,
    -0x7fffffffffffffffLL };
  static const double aReal[] = { 0.0, -0.0, 0.5, 1.0, -1.0, 1.5, -2.5, 3.0,
    1e15, 1e16, 9.2233720368547758e18, -9.2233720368547758e18, 1e300, 1e-300,
    0.1, 7.0, 1.0/0.0, -1.0/0.0, 123456789.125 };
  static const char *azText[] = { "", "0", "1", "-1", "12", " 12 ", "12abc",
    "abc", "ABC", "abc ", "Abc", "1.5", "1e3", "-0", "0x10", "9223372036854775807",
    "9223372036854775808", "-9223372036854775809", "1e400", "nan", "  3.0  ",
    "\xc3\xa9t\xc3\xa9", "x\x80y", "7", "a\0b" };
  static const int anText[] = { 0,1,1,2,2,4,5,3,3,4,3,3,3,2,4,19,19,20,5,3,7,5,3,1,3 };
  int k;
  for(k=0; k<(int)(sizeof(aInt)/sizeof(aInt[0])); k++){
    aVal[nVal].eType = 1; aVal[nVal++].i = aInt[k];
  }
  for(k=0; k<(int)(sizeof(aReal)/sizeof(aReal[0])); k++){
    aVal[nVal].eType = 2; aVal[nVal++].r = aReal[k];
  }
  for(k=0; k<(int)(sizeof(azText)/sizeof(azText[0])); k++){
    aVal[nVal].eType = 3; aVal[nVal].z = azText[k]; aVal[nVal++].n = anText[k];
  }
  aVal[nVal].eType = 4; aVal[nVal].z = "\x01\x02"; aVal[nVal++].n = 2;
  aVal[nVal].eType = 4; aVal[nVal].z = "abc"; aVal[nVal++].n = 3;
  aVal[nVal].eType = 4; aVal[nVal].z = ""; aVal[nVal++].n = 0;
  aVal[nVal].eType = 4; aVal[nVal].z = "12"; aVal[nVal++].n = 2;
  aVal[nVal++].eType = 5;
  aVal[nVal++].eType = 5;
  aVal[nVal].eType = 6; aVal[nVal++].n = 3;
}

static void printVal(Val *v){
  switch( v->eType ){
    case 1: printf(" int %lld", v->i); break;
    case 2: { u64 x; memcpy(&x, &v->r, 8); printf(" real %016llx", x); break; }
    case 3: printf(" text "); hex((const unsigned char*)v->z, v->n); break;
    case 4: printf(" blob "); hex((const unsigned char*)v->z, v->n); break;
    case 5: printf(" null"); break;
    default: printf(" zero %d", v->n); break;
  }
}

static void bindVal(sqlite3_stmt *p, int i, Val *v){
  switch( v->eType ){
    case 1: sqlite3_bind_int64(p, i, v->i); break;
    case 2: sqlite3_bind_double(p, i, v->r); break;
    case 3: sqlite3_bind_text(p, i, v->z, v->n, SQLITE_STATIC); break;
    case 4: sqlite3_bind_blob(p, i, v->z, v->n, SQLITE_STATIC); break;
    case 5: sqlite3_bind_null(p, i); break;
    default: sqlite3_bind_zeroblob(p, i, v->n); break;
  }
}

/* A register as OP_ResultRow left it. */
static void printMem(Mem *p){
  int f = p->flags & 0x0c3f;
  printf(" [%x", f);
  if( f & (MEM_Int|MEM_IntReal) ) printf(" i%lld", p->u.i);
  if( f & MEM_Real ){ u64 x; memcpy(&x, &p->u.r, 8); printf(" r%016llx", x); }
  if( f & (MEM_Str|MEM_Blob) ){ printf(" z"); hex(p->n ? (u8*)p->z : (u8*)"", p->n); }
  if( f & MEM_Str ) printf(" e%d", p->enc);
  if( f & MEM_Zero ) printf(" n%d", p->u.nZero);
  printf("]");
}

/* ------------------------------------------------------------------ */
/* Programs                                                            */
/* ------------------------------------------------------------------ */
static int printProgram(sqlite3_stmt *pStmt){
  Vdbe *v = (Vdbe*)pStmt;
  int i, j, nMem;
  for(i=0; i<v->nOp; i++){
    if( !opOk(&v->aOp[i]) ){
      printf("skip %s\n", sqlite3OpcodeName(v->aOp[i].opcode));
      return 0;
    }
  }
  nMem = v->nMem - v->nCursor - ((v->nCursor==0 && v->nMem>0) ? 1 : 0);
  printf("ready %d %d %d %d\n", nMem, v->nCursor, v->nVar, v->nOp);
  for(i=0; i<v->nOp; i++){
    Op *pOp = &v->aOp[i];
    printf("op %d %d %d %d %d", pOp->opcode, pOp->p1, pOp->p2, pOp->p3, pOp->p5);
    switch( pOp->p4type ){
      case P4_NOTUSED: printf(" none"); break;
      case P4_INT32: printf(" int %d", pOp->p4.i); break;
      case P4_STATIC: case P4_DYNAMIC:
        if( pOp->opcode==OP_Blob && pOp->p4.z ){
          printf(" str "); hex((u8*)pOp->p4.z, pOp->p1);
        }else{
          printf(" str "); hex((u8*)pOp->p4.z, pOp->p4.z ? (int)strlen(pOp->p4.z) : 0);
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
      default: printf(" unknown %d", pOp->p4type); break;
    }
    printf("\n");
  }
  return 1;
}

static void runAll(sqlite3 *db, sqlite3_stmt *pStmt, int nRun){
  int r, i, rc, nVar = sqlite3_bind_parameter_count(pStmt);
  for(r=0; r<nRun; r++){
    printf("run");
    for(i=1; i<=nVar; i++){
      static Val zero25 = { 6, 0, 0.0, 0, 25 };
      /* Parameter 6 (only hand-built programs have one) is often a long
      ** zero-blob, for records near SQLITE_LIMIT_LENGTH. */
      Val *v = (i==6 && rndN(4)==0) ? &zero25 : &aVal[rndN(nVal)];
      printVal(v);
      bindVal(pStmt, i, v);
    }
    printf("\n");
    while( (rc = sqlite3_step(pStmt))==SQLITE_ROW ){
      Vdbe *v = (Vdbe*)pStmt;
      printf("row");
      for(i=0; i<v->nResColumn; i++) printMem(&v->pResultRow[i]);
      printf("\n");
    }
    if( rc==SQLITE_DONE ){
      printf("done\n");
    }else{
      const char *z = sqlite3_errmsg(db);
      printf("error %d ", rc); hex((const u8*)z, (int)strlen(z)); printf("\n");
    }
    sqlite3_reset(pStmt);
  }
}

static const char *azSql[] = {
  /* Arithmetic */
  "SELECT ?1 + ?2, ?1 - ?2, ?1 * ?2, ?1 / ?2, ?1 % ?2",
  "SELECT ?1 + 1, ?1 - 1, ?1 * 2, ?1 / 2, ?1 % 3, -?1, +?1",
  "SELECT 9223372036854775807 + ?1, -9223372036854775808 - ?1, ?1 * 4611686018427387904",
  "SELECT (-9223372036854775807-1) / ?1, (-9223372036854775807-1) % ?1, 1.5 % ?1",
  "SELECT ?1 / 0, ?1 % 0, ?1 / 0.0, ?1 % 0.5, 7 / ?1, 7.0 / ?1",
  /* Bits */
  "SELECT ?1 & ?2, ?1 | ?2, ?1 << ?2, ?1 >> ?2, ~?1",
  "SELECT 1 << ?1, -1 >> ?1, -8 << ?1, 12345 >> ?1, ?1 << -1, ?1 >> -3",
  /* Text */
  "SELECT ?1 || ?2, ?1 || 'x', 'x' || ?1, ?1 || ?2 || ?3",
  "SELECT 'abc' || ?1, x'00ff' || ?1, ?1 || 1.5, ?1 || 7",
  /* Comparison, no affinity */
  "SELECT ?1 = ?2, ?1 == ?2, ?1 != ?2, ?1 <> ?2, ?1 < ?2, ?1 <= ?2, ?1 > ?2, ?1 >= ?2",
  "SELECT ?1 IS ?2, ?1 IS NOT ?2, ?1 IS DISTINCT FROM ?2, ?1 IS NOT DISTINCT FROM ?2",
  "SELECT ?1 = ?2 COLLATE NOCASE, ?1 < ?2 COLLATE NOCASE, ?1 = ?2 COLLATE RTRIM, ?1 > ?2 COLLATE RTRIM",
  "SELECT 5 = ?1, ?1 = 5.0, '5' = ?1, ?1 < 'b', x'0102' = ?1, ?1 > 1e300",
  /* Comparison with affinity (from CAST) */
  "SELECT CAST(?1 AS TEXT) = ?2, CAST(?1 AS TEXT) < ?2, ?2 = CAST(?1 AS TEXT)",
  "SELECT CAST(?1 AS INTEGER) = ?2, CAST(?1 AS REAL) < ?2, CAST(?1 AS NUMERIC) >= ?2",
  "SELECT CAST(?1 AS INTEGER), CAST(?1 AS REAL), CAST(?1 AS TEXT), CAST(?1 AS BLOB), CAST(?1 AS NUMERIC)",
  "SELECT CAST(?1 AS FLOAT), CAST(?1 AS VARCHAR(10)), CAST(?1 AS BOOLEAN), CAST(?1 AS whatever)",
  /* Logic */
  "SELECT ?1 AND ?2, ?1 OR ?2, NOT ?1, ?1 AND NOT ?2, NOT (?1 OR ?2)",
  "SELECT ?1 IS TRUE, ?1 IS FALSE, ?1 IS NOT TRUE, ?1 IS NOT FALSE",
  "SELECT ?1 IS NULL, ?1 NOTNULL, ?1 ISNULL, ?1 NOT NULL",
  /* CASE, BETWEEN, IN */
  "SELECT CASE ?1 WHEN ?2 THEN 'a' WHEN ?3 THEN 'b' ELSE 'c' END",
  "SELECT CASE WHEN ?1 THEN ?2 WHEN ?2 THEN ?3 END, CASE WHEN ?1 > ?2 THEN 1 ELSE 0 END",
  "SELECT ?1 BETWEEN ?2 AND ?3, ?1 NOT BETWEEN ?2 AND ?3",
  "SELECT ?1 IN (?2, ?3), ?1 NOT IN (?2, ?3), ?1 IN (?2)",
  /* Row values */
  "SELECT (?1, ?2) < (?2, ?3), (?1, ?2) = (?3, ?1), (?1, ?2, ?3) >= (1, 2, 3)",
  "SELECT (?1, ?2) IS (?2, ?1), (?1, ?2) <= (?3, ?3), (?1, ?2) != (?2, ?1)",
  /* Mixed expressions */
  "SELECT ?1 + ?2 * ?3 - ?1 / ?2, (?1 + ?2) * ?3, ?1 || ?2 = ?3",
  "SELECT (?1 > ?2) + (?2 > ?3), (?1 = ?2) || (?2 = ?3), -(-?1), ~~?1",
  /* Control flow */
  "SELECT ?1 WHERE ?2",
  "SELECT ?1 WHERE ?2 > ?3",
  "SELECT ?1 LIMIT ?2",
  "SELECT ?1 LIMIT ?2 OFFSET ?3",
  "SELECT ?1 UNION ALL SELECT ?2 UNION ALL SELECT ?3",
  "SELECT ?1, ?2 UNION ALL SELECT ?2, ?1 LIMIT ?3",
  "VALUES (?1), (?2), (?3)",
  "SELECT * FROM (VALUES (?1, ?2), (?3, ?1))",
  "SELECT x + 1 FROM (SELECT ?1 AS x UNION ALL SELECT ?2)",
  "WITH c(x) AS (SELECT ?1) SELECT x, x || x FROM c",
  "SELECT (SELECT ?1), (SELECT ?2 WHERE ?3)",
  "SELECT EXISTS (SELECT 1 WHERE ?1), NOT EXISTS (SELECT 1 WHERE ?2)",
  "SELECT ?1 = (SELECT ?2), ?1 IN (SELECT ?2)",
  /* Compound SELECTs with ORDER BY: the merge (Compare, Permutation, Jump) */
  "SELECT ?1 AS x UNION SELECT ?2 ORDER BY 1",
  "SELECT ?1 AS x UNION ALL SELECT ?2 UNION ALL SELECT ?3 ORDER BY 1",
  "SELECT ?1 AS x, ?2 AS y EXCEPT SELECT ?2, ?3 ORDER BY 2, 1",
  "SELECT ?1 AS x INTERSECT SELECT ?2 ORDER BY x DESC",
  "SELECT ?1 AS a, ?2 AS b UNION ALL SELECT ?3, ?1 UNION ALL SELECT ?2, ?3 ORDER BY b, a LIMIT ?3",
  "SELECT ?1 AS a, ?2 AS b UNION SELECT ?2, ?1 ORDER BY b COLLATE NOCASE DESC, a NULLS LAST",
  "SELECT ?1 AS a UNION ALL SELECT ?2 ORDER BY a LIMIT ?3 OFFSET 1",
  "SELECT ?1 WHERE NOT ?2",
  "SELECT CASE WHEN NOT ?1 THEN 1 ELSE 2 END, ?1 = ?2 AND ?1 = ?3, ?1 = ?2 OR ?2 = ?3",
  "SELECT (?1, ?2) IN (VALUES (?2, ?3)), (?1, ?2) = (SELECT ?2, ?1)",
  /* Constants */
  "SELECT 1, 2.5, 'abc', x'0102', NULL, 9223372036854775807, -9223372036854775808, 1e308 * 10",
  "SELECT 'a' || 'b', 1 / 0, 7 % 2, -7 % 3, 7 % -3, 1 << 63, 1 << 64",
  0
};


/* ------------------------------------------------------------------ */
/* Hand-built programs                                                 */
/* ------------------------------------------------------------------ */
/*
** Opcodes that compiled SQL only produces with tables or functions are
** tested in small programs built with C's own builder:
**
**    0  Init       -> 1
**    1  Variable   ?1..?6 -> r1..r6
**    7  ...the opcodes under test...  (jumps go to "J")
**       ResultRow  r1..r8
**       Halt
**    J: Integer    1 -> r8
**       ResultRow  r1..r8
**       Halt
**
** Registers r7 and r8 start NULL.  Some templates first make sure an
** operand is an integer with MustBeInt (jumping to J if not), as code
** generation does before opcodes that read the integer without checking.
*/
#define J (-1)          /* placeholder for the jump target */
#define A(k) (-1000-(k))  /* placeholder for the address of template op k */
typedef struct HOp HOp;
struct HOp { int op, p1, p2, p3, p5; const char *z; int p4type; };
#define HEND {-1,0,0,0,0,0,0}
static const HOp aHand[][7] = {
  {{OP_SoftNull,1,0,0,0,0,0}, HEND},
  {{OP_MustBeInt,1,J,0,0,0,0}, {OP_IntCopy,1,7,0,0,0,0}, HEND},
  {{OP_SCopy,2,7,0,0,0,0}, HEND},
  {{OP_MustBeInt,1,J,0,0,0,0}, {OP_String,5,7,1,3,"hello",P4_STATIC}, HEND},
  {{OP_String,0,7,0,0,"",P4_STATIC}, HEND},
  {{OP_HaltIfNull,19,2,1,0,"NOT NULL constraint failed: t.x",P4_STATIC}, HEND},
  {{OP_Halt,19,2,0,1,"t.x",P4_STATIC}, HEND},
  {{OP_Halt,19,2,0,3,0,0}, HEND},
  {{OP_Halt,19,2,0,4,"",P4_STATIC}, HEND},
  {{OP_Halt,1,2,2,0,0,0}, HEND},
  {{OP_Halt,19,4,0,0,"custom message",P4_STATIC}, HEND},
  {{OP_MemMax,1,2,0,0,0,0}, HEND},
  {{OP_MustBeInt,1,J,0,0,0,0}, {OP_IfNotZero,1,J,0,0,0,0}, HEND},
  {{OP_MustBeInt,1,J,0,0,0,0}, {OP_IfPos,1,J,3,0,0,0}, HEND},
  {{OP_MustBeInt,1,J,0,0,0,0}, {OP_DecrJumpZero,1,J,0,0,0,0}, HEND},
  {{OP_MustBeInt,1,J,0,0,0,0}, {OP_MustBeInt,2,J,0,0,0,0}, {OP_OffsetLimit,1,7,2,0,0,0}, HEND},
  {{OP_AddImm,1,5,0,0,0,0}, HEND},
  {{OP_AddImm,1,-1,0,0,0,0}, HEND},
  {{OP_RealAffinity,1,0,0,0,0,0}, {OP_RealAffinity,2,0,0,0,0,0}, HEND},
  {{OP_Affinity,1,3,0,0,"CDE",P4_STATIC}, HEND},
  {{OP_Affinity,1,3,0,0,"ABF",P4_STATIC}, HEND},
  {{OP_MakeRecord,1,3,7,0,"DBE",P4_STATIC}, HEND},
  {{OP_MakeRecord,1,6,7,0,0,0}, HEND},
  {{OP_MakeRecord,1,6,7,2,0,0}, HEND},
  {{OP_MakeRecord,5,2,7,0,0,0}, HEND},
  {{OP_IsType,-1,J,1,0x05,0,0}, HEND},
  {{OP_IsType,-1,J,2,0x1a,0,0}, HEND},
  {{OP_MustBeInt,2,J,0,0,0,0}, {OP_SetSubtype,2,1,0,0,0,0}, {OP_GetSubtype,1,7,0,0,0,0}, {OP_ClrSubtype,1,0,0,0,0,0}, {OP_GetSubtype,1,8,0,0,0,0}, HEND},
  {{OP_MustBeInt,2,J,0,0,0,0}, {OP_SetSubtype,2,1,0,0,0,0}, {OP_Copy,1,7,0,2,0,0}, {OP_GetSubtype,7,8,0,0,0,0}, HEND},
  {{OP_CollSeq,7,0,0,0,"NOCASE",-100}, HEND},
  {{OP_Move,1,7,2,0,0,0}, HEND},
  {{OP_Copy,1,7,1,0,0,0}, HEND},
  {{OP_BitNot,1,1,0,0,0,0}, HEND},
  {{OP_Add,1,1,1,0,0,0}, {OP_Multiply,2,2,7,0,0,0}, HEND},
  {{OP_Concat,1,2,2,0,0,0}, HEND},
  {{OP_Null,1,7,8,0,0,0}, {OP_Eq,7,J,8,0x80,0,0}, HEND},
  {{OP_Null,0,7,8,0,0,0}, {OP_Eq,7,J,8,0x80,0,0}, HEND},
  {{OP_Null,1,7,7,0,0,0}, {OP_Eq,1,J,7,0x80,0,0}, HEND},
  {{OP_Eq,1,J,2,0x10,0,0}, HEND},
  {{OP_Lt,1,J,2,0x80,0,0}, HEND},
  {{OP_Ge,1,J,2,0x80,0,0}, HEND},
  {{OP_Ne,1,J,2,0x90,0,0}, HEND},
  {{OP_Lt,1,J,2,0x43,"NOCASE",-100}, HEND},
  {{OP_Ge,1,J,2,0x42,"RTRIM",-100}, HEND},
  {{OP_Gt,1,J,2,0x45,0,0}, HEND},
  {{OP_Le,1,J,2,0x41,"BINARY",-100}, HEND},
  {{OP_Eq,1,J,2,0x46,0,0}, HEND},
  {{OP_Blob,3,7,0,0,0,0}, HEND},
  {{OP_Blob,0,7,0,0,0,0}, HEND},
  {{OP_Cast,1,0x45,0,0,0,0}, {OP_Cast,2,0x46,0,0,0,0}, {OP_Cast,3,0x41,0,0,0,0}, HEND},
  {{OP_Not,1,1,0,0,0,0}, {OP_IsTrue,2,2,1,0,0,0}, HEND},
  {{OP_IsTrue,1,7,0,0,0,-101}, HEND},
  {{OP_Noop,0,0,0,0,0,0}, {OP_Explain,1,0,0,0,"SCAN t",P4_STATIC}, HEND},
  /* A coroutine that is yielded to again after it ended */
  {{OP_InitCoroutine,7,A(3),A(1),0,0,0}, {OP_Integer,5,6,0,0,0,0},
   {OP_EndCoroutine,7,0,0,0,0,0}, {OP_Yield,7,A(4),0,0,0,0},
   {OP_Yield,7,J+100,0,0,0,0}, HEND},
  {{OP_Permutation,0,0,0,0,0,-102}, {OP_Compare,1,4,3,1,0,-103}, {OP_Jump,J,J+100,J+200,0,0,0}, HEND},
  {{OP_Compare,1,4,3,0,0,-104}, {OP_Jump,J+200,J,J+100,0,0,0}, HEND},
  {{OP_Copy,1,4,1,0,0,0}, {OP_Compare,1,4,3,0,0,-103}, {OP_Jump,J,J+100,J+200,0,0,0}, HEND},
  {{OP_Copy,1,4,0,0,0,0}, {OP_Compare,1,4,3,0,0,-103}, {OP_Jump,J+100,J+200,J,0,0,0}, HEND},
};
#define NHAND (int)(sizeof(aHand)/sizeof(aHand[0]))

/* Build hand program k as a statement. */
static sqlite3_stmt *handProgram(sqlite3 *db, int k){
  Parse sParse;
  Vdbe *v;
  int i, nOp, aFix[8], nFix = 0, addrJ;
  memset(&sParse, 0, sizeof(sParse));
  sqlite3ParseObjectInit(&sParse, db);
  v = sqlite3GetVdbe(&sParse);
  for(i=1; i<=6; i++) sqlite3VdbeAddOp2(v, OP_Variable, i, i);
  sqlite3VdbeAddOp3(v, OP_Null, 0, 7, 8);
  int base = sqlite3VdbeCurrentAddr(v);
  for(nOp=0; aHand[k][nOp].op>=0; nOp++){
    const HOp *h = &aHand[k][nOp];
    int addr = sqlite3VdbeAddOp3(v, h->op,
        h->p1<=A(0) ? base-1000-h->p1 : h->p1,
        h->p2<=A(0) ? base-1000-h->p2 : h->p2,
        h->p3<=A(0) ? base-1000-h->p3 : h->p3);
    sqlite3VdbeChangeP5(v, (u16)h->p5);
    if( h->p4type==P4_STATIC ){
      sqlite3VdbeChangeP4(v, addr, h->z, P4_STATIC);
    }else if( h->p4type==-100 ){
      sqlite3VdbeChangeP4(v, addr, (char*)sqlite3FindCollSeq(db, ENC(db), h->z, 0), P4_COLLSEQ);
    }else if( h->p4type==-101 ){
      sqlite3VdbeChangeP4(v, addr, SQLITE_INT_TO_PTR(1), P4_INT32);
    }else if( h->p4type==-102 ){
      u32 *a = sqlite3DbMallocRaw(db, 4*sizeof(u32));
      a[0] = 3; a[1] = 2; a[2] = 0; a[3] = 1;
      sqlite3VdbeChangeP4(v, addr, (char*)a, P4_INTARRAY);
    }else if( h->p4type==-103 || h->p4type==-104 ){
      KeyInfo *pKI = sqlite3KeyInfoAlloc(db, 3, 0);
      pKI->aColl[0] = sqlite3FindCollSeq(db, ENC(db), "NOCASE", 0);
      pKI->aColl[1] = sqlite3FindCollSeq(db, ENC(db), "BINARY", 0);
      pKI->aColl[2] = 0;
      pKI->aSortFlags[1] = KEYINFO_ORDER_DESC;
      pKI->aSortFlags[2] = h->p4type==-103 ? KEYINFO_ORDER_BIGNULL : 0;
      sqlite3VdbeChangeP4(v, addr, (char*)pKI, P4_KEYINFO);
    }
    if( h->op==OP_Jump ){
      aFix[nFix++] = addr*4+1; aFix[nFix++] = addr*4+2; aFix[nFix++] = addr*4+3;
    }else if( h->p2==J || h->p2==J+100 ){
      aFix[nFix++] = addr*4 + 2;
    }
  }
  sqlite3VdbeAddOp2(v, OP_ResultRow, 1, 8);
  sqlite3VdbeAddOp0(v, OP_Halt);
  addrJ = sqlite3VdbeAddOp2(v, OP_Integer, 1, 8);
  sqlite3VdbeAddOp2(v, OP_ResultRow, 1, 8);
  sqlite3VdbeAddOp0(v, OP_Halt);
  /* Jump targets: J is addrJ, J+100 the first ResultRow, J+200 its Halt. */
  for(i=0; i<nFix; i++){
    Op *pOp = &v->aOp[aFix[i]/4];
    int *pp = (aFix[i]%4)==1 ? &pOp->p1 : (aFix[i]%4)==2 ? &pOp->p2 : &pOp->p3;
    if( *pp==J ) *pp = addrJ;
    else if( *pp==J+100 ) *pp = addrJ-2;
    else if( *pp==J+200 ) *pp = addrJ-1;
  }
  sParse.nMem = 8;
  sParse.nVar = 6;
  sqlite3VdbeSetNumCols(v, 8);
  sqlite3VdbeMakeReady(v, &sParse);
  v->prepFlags = SQLITE_PREPARE_SAVESQL;
  sParse.pVdbe = 0;
  sqlite3ParseObjectReset(&sParse);
  return (sqlite3_stmt*)v;
}

int main(void){
  static const char *azEnc[] = { 0, "UTF-8", "UTF-16le", "UTF-16be" };
  int e, k;
  buildValues();
  for(e=1; e<=3; e++){
    sqlite3 *db;
    char zSql[64];
    sqlite3_open(":memory:", &db);
    sqlite3_snprintf(sizeof(zSql), zSql, "PRAGMA encoding='%s'", azEnc[e]);
    sqlite3_exec(db, zSql, 0, 0, 0);
    printf("encoding %d\n", e);
    for(k=0; azSql[k]; k++){
      sqlite3_stmt *pStmt = 0;
      printf("sql "); hex((const u8*)azSql[k], (int)strlen(azSql[k])); printf("\n");
      if( sqlite3_prepare_v2(db, azSql[k], -1, &pStmt, 0)!=SQLITE_OK ){
        printf("prepare error %s\n", sqlite3_errmsg(db));
        continue;
      }
      if( printProgram(pStmt) ) runAll(db, pStmt, 80);
      sqlite3_finalize(pStmt);
    }
    for(k=0; k<NHAND; k++){
      sqlite3_stmt *pStmt = handProgram(db, k);
      printf("hand %d\n", k);
      if( printProgram(pStmt) ) runAll(db, pStmt, 40);
      sqlite3_finalize(pStmt);
    }
    /* Again with the smallest SQLITE_LIMIT_LENGTH (SQLITE_MIN_LENGTH, 30):
    ** "string or blob too big". */
    sqlite3_limit(db, SQLITE_LIMIT_LENGTH, 1);
    printf("limit %d\n", sqlite3_limit(db, SQLITE_LIMIT_LENGTH, -1));
    for(k=0; k<12; k++){
      sqlite3_stmt *pStmt = 0;
      printf("sql "); hex((const u8*)azSql[k], (int)strlen(azSql[k])); printf("\n");
      if( sqlite3_prepare_v2(db, azSql[k], -1, &pStmt, 0)!=SQLITE_OK ){
        printf("prepare error %s\n", sqlite3_errmsg(db));
        continue;
      }
      if( printProgram(pStmt) ) runAll(db, pStmt, 20);
      sqlite3_finalize(pStmt);
    }
    for(k=0; k<NHAND; k++){
      sqlite3_stmt *pStmt = handProgram(db, k);
      printf("hand %d\n", k);
      if( printProgram(pStmt) ) runAll(db, pStmt, 20);
      sqlite3_finalize(pStmt);
    }
    sqlite3_close(db);
  }
  return 0;
}
