/*
** Golden data for VDBE values and records (vdbemem.c, the record code of
** vdbeaux.c, applyAffinity and OP_MakeRecord in vdbe.c).
**
** Built against the SQLite amalgamation (#include "sqlite3.c").
**
** Part 1, values: about a hundred values (integers, reals, text that does
** and does not look like a number in all three encodings, blobs,
** zero-blobs, NULL) go through every conversion: stringify, the integer,
** real and boolean values, numerify/integerify/realify, CAST to each type,
** each affinity, the numeric type, and the text in each encoding.  Then
** pairs are compared with each built-in collation.
**
** Part 2, records: rows of those values are inserted with SQL into a table
** with one column of each affinity, in UTF-8 and both UTF-16 databases,
** and each stored record is read back through the b-tree.  Then pairs of
** records are compared (sqlite3VdbeRecordCompare and the fast path that
** sqlite3VdbeFindCompare picks) under various collations, sort orders,
** field counts and default results.
**
** Usage: vdbe_mem_golden > vdbe_mem.txt
*/
#include "sqlite3.c"

static unsigned long long rngState = 0x0123456789ABCDEFULL;
static unsigned rnd(void){
  rngState ^= rngState << 13; rngState ^= rngState >> 7; rngState ^= rngState << 17;
  return (unsigned)(rngState >> 11);
}
static unsigned rndN(unsigned n){ return rnd() % n; }

static sqlite3 *db;

/* ------------------------------------------------------------------ */
/* Printing                                                            */
/* ------------------------------------------------------------------ */

static void hex(const unsigned char *a, int n){
  int i;
  if( n==0 ) printf("-");
  for(i=0; i<n; i++) printf("%02x", a[i]);
}

#define FLAG_MASK 0x0d3f   /* type bits, MEM_Cleared, MEM_Zero, MEM_Subtype */

static void printMem(Mem *p){
  int f = p->flags & FLAG_MASK;
  printf(" f=%x", f);
  if( f & (MEM_Int|MEM_IntReal) ) printf(" i=%lld", p->u.i);
  if( f & MEM_Real ){
    u64 x; memcpy(&x, &p->u.r, 8); printf(" r=%016llx", x);
  }
  if( f & (MEM_Str|MEM_Blob) ){ printf(" z="); hex((u8*)p->z, p->n); }
  if( f & MEM_Str ) printf(" e=%d", p->enc);
  if( f & MEM_Zero ) printf(" nz=%d", p->u.nZero);
}

/* ------------------------------------------------------------------ */
/* Values                                                              */
/* ------------------------------------------------------------------ */

typedef struct Val Val;
struct Val {
  int eType;            /* 1 int, 2 real, 3 text, 4 blob, 5 null, 6 zeroblob */
  i64 i;
  double r;
  int enc;              /* text encoding */
  unsigned char z[64];
  int n;
};
static Val aVal[200];
static int nVal;

static void addInt(i64 i){ aVal[nVal].eType = 1; aVal[nVal++].i = i; }
static void addReal(double r){ aVal[nVal].eType = 2; aVal[nVal++].r = r; }
static void addText(const char *z, int enc){
  Val *v = &aVal[nVal++];
  int n = (int)strlen(z), k;
  v->eType = 3; v->enc = enc;
  if( enc==SQLITE_UTF8 ){
    memcpy(v->z, z, n); v->n = n;
  }else{
    for(k=0; k<n; k++){
      if( enc==SQLITE_UTF16LE ){ v->z[2*k] = z[k]; v->z[2*k+1] = 0; }
      else{ v->z[2*k] = 0; v->z[2*k+1] = z[k]; }
    }
    v->n = 2*n;
  }
}
static void addRawText(const unsigned char *z, int n, int enc){
  Val *v = &aVal[nVal++];
  v->eType = 3; v->enc = enc; memcpy(v->z, z, n); v->n = n;
}
static void addBlob(const char *z, int n){
  Val *v = &aVal[nVal++];
  v->eType = 4; memcpy(v->z, z, n); v->n = n;
}
static void addNull(void){ aVal[nVal++].eType = 5; }
static void addZero(int n){ aVal[nVal].eType = 6; aVal[nVal++].n = n; }

static void buildValues(void){
  static const char *azNum[] = {
    "0", "1", "-1", "12", " 12 ", "12 ", "+7", "-0", "1e5", "1.5", "-2.50",
    "1.0", "1e400", "-1e400", "0x10", "12abc", "abc", "", " ", "-", ".",
    "9223372036854775807", "9223372036854775808", "-9223372036854775808",
    "-9223372036854775809", "  -3.5e-2  ", "4.0e0", "1e-400", "123456789012345678901",
    "2.5e15", "0.1", "1e15", "9007199254740993", "-12x", "1.", ".5", "1e", "1e+",
    "Inf", "NaN", "12\001", "-0.0", "0.0", "-0e5", "9007199254740993x",
    "9007199254740993 x", " 9007199254740993e0", "-9007199254740993.",
    "9007199254740993.0", "18446744073709551616x"
  };
  static const char *azPlain[] = {
    "hello", "Hello", "HELLO", "hello ", "hello  ", "hellO", "abc", "ABD", "a",
    "zz", "\xc3\xa9t\xc3\xa9", "\xf0\x9f\x98\x80", "\xff\xfe", "x\x80y"
  };
  int i;
  static const i64 aInt[] = { 0, 1, -1, 2, 127, 128, -128, -129, 32767, 32768,
    8388607, 8388608, 2147483647, 2147483648LL, 140737488355327LL,
    140737488355328LL, 9007199254740992LL, 9007199254740993LL,
    0x7fffffffffffffffLL, -0x7fffffffffffffffLL-1, 1000000, -42 };
  static const double aReal[] = { 0.0, -0.0, 1.0, -1.0, 1.5, 0.1, 1e15, 1e16,
    123456789.125, 9.2233720368547758e18, 9.2233720368547748e18,
    -9.2233720368547758e18, -9.2233720368547748e18, 1e300, -1e-300, 2.5, 3.0e-5, 1.0/0.0, -1.0/0.0,
    4503599627370496.0, 2251799813685248.0, 2251799813685247.0, 0.5, 100.0 };
  for(i=0; i<(int)(sizeof(aInt)/sizeof(aInt[0])); i++) addInt(aInt[i]);
  for(i=0; i<(int)(sizeof(aReal)/sizeof(aReal[0])); i++) addReal(aReal[i]);
  for(i=0; i<(int)(sizeof(azNum)/sizeof(azNum[0])); i++){
    addText(azNum[i], SQLITE_UTF8);
    if( i%3==0 ) addText(azNum[i], SQLITE_UTF16LE);
    if( i%4==1 ) addText(azNum[i], SQLITE_UTF16BE);
  }
  for(i=0; i<(int)(sizeof(azPlain)/sizeof(azPlain[0])); i++){
    addText(azPlain[i], SQLITE_UTF8);
    if( i%2==0 ) addText(azPlain[i], SQLITE_UTF16LE);
  }
  { static const unsigned char a[] = {'1',0,'2',0,0xe9,0x00,'3',0};
    addRawText(a, 8, SQLITE_UTF16LE); addRawText(a, 7, SQLITE_UTF16LE); }
  { static const unsigned char a[] = {0xff,0xfe,'4',0,'2',0};
    addRawText(a, 6, SQLITE_UTF16LE); }
  { static const unsigned char a[] = {0,'5',0xd8,0x3d,0xde,0x00};
    addRawText(a, 6, SQLITE_UTF16BE); }
  /* A byte-order mark alone, a mark that disagrees with the declared
  ** order, lone surrogates and odd lengths, U+01xx inside a number. */
  { static const unsigned char a[] = {0xff,0xfe}; addRawText(a, 2, SQLITE_UTF16LE); }
  { static const unsigned char a[] = {0xfe,0xff}; addRawText(a, 2, SQLITE_UTF16BE); }
  { static const unsigned char a[] = {0xfe,0xff,0,'7'}; addRawText(a, 4, SQLITE_UTF16LE); }
  { static const unsigned char a[] = {0x00,0xd8,'a',0,'b'}; addRawText(a, 5, SQLITE_UTF16LE); }
  { static const unsigned char a[] = {0xdc,0x00,0,'x'}; addRawText(a, 4, SQLITE_UTF16BE); }
  { static const unsigned char a[] = {'1',0,0x31,0x01}; addRawText(a, 4, SQLITE_UTF16LE); }
  { static const unsigned char a[] = {0,'2',0x01,0x35}; addRawText(a, 4, SQLITE_UTF16BE); }
  /* Trailing NULs (RTRIM trims only spaces). */
  addRawText((const unsigned char*)"ab\0", 3, SQLITE_UTF8);
  addRawText((const unsigned char*)"ab \0", 4, SQLITE_UTF8);
  addText("ab", SQLITE_UTF8);
  /* Lengths either side of the one-byte serial type limit (127). */
  { char b[58]; memset(b, 'q', 58);
    addBlob(b, 57); addBlob(b, 58); b[0] = 'r'; addBlob(b, 58);
    addRawText((unsigned char*)b, 57, SQLITE_UTF8);
    addRawText((unsigned char*)b, 58, SQLITE_UTF8); }
  addBlob("12", 2); addBlob("abc", 3); addBlob("", 0); addBlob("\0\0", 2);
  addBlob("1.5e3", 5); addBlob("\x80\x81", 2); addBlob("hello", 5);
  addNull(); addZero(0); addZero(3); addZero(10);
}

static void makeMem(Mem *p, Val *v){
  sqlite3VdbeMemInit(p, db, MEM_Null);
  switch( v->eType ){
    case 1: sqlite3VdbeMemSetInt64(p, v->i); break;
    case 2: sqlite3VdbeMemSetDouble(p, v->r); break;
    case 3: sqlite3VdbeMemSetStr(p, (char*)v->z, v->n, v->enc, SQLITE_TRANSIENT); break;
    case 4: sqlite3VdbeMemSetStr(p, (char*)v->z, v->n, 0, SQLITE_TRANSIENT); break;
    case 5: break;
    case 6: sqlite3VdbeMemSetZeroBlob(p, v->n); break;
  }
}

static void printVal(int k, Val *v){
  printf("v %d ", k);
  switch( v->eType ){
    case 1: printf("int %lld", v->i); break;
    case 2: { u64 x; memcpy(&x, &v->r, 8); printf("real %016llx", x); break; }
    case 3: printf("text %d ", v->enc); hex(v->z, v->n); break;
    case 4: printf("blob "); hex(v->z, v->n); break;
    case 5: printf("null"); break;
    case 6: printf("zero %d", v->n); break;
  }
  printf("\n");
}

static void values(void){
  int k, a, e;
  static const int aEnc[] = { SQLITE_UTF8, SQLITE_UTF16LE, SQLITE_UTF16BE };
  static const char aAff[] = { 0x40, 0x41, 0x42, 0x43, 0x44, 0x45, 0x46 };
  for(k=0; k<nVal; k++){
    Mem m;
    printVal(k, &aVal[k]);
    makeMem(&m, &aVal[k]);
    printf("mem"); printMem(&m); printf("\n");
    printf("type %d\n", sqlite3_value_type(&m));
    printf("int %lld\n", sqlite3VdbeIntValue(&m));
    { double r = sqlite3VdbeRealValue(&m); u64 x; memcpy(&x, &r, 8);
      printf("real %016llx\n", x); }
    printf("bool %d %d\n", sqlite3VdbeBooleanValue(&m, 0), sqlite3VdbeBooleanValue(&m, 1));
    sqlite3VdbeMemRelease(&m);
    for(e=0; e<3; e++){
      int force;
      for(force=0; force<2; force++){
        makeMem(&m, &aVal[k]);
        if( m.flags & (MEM_Int|MEM_Real|MEM_IntReal) ){
          sqlite3VdbeMemStringify(&m, aEnc[e], force);
          printf("str %d %d", aEnc[e], force); printMem(&m); printf("\n");
          { int e2 = aEnc[(e+force+1)%3];
            const void *z = sqlite3ValueText(&m, e2);
            printf("strtext %d %s", e2, z ? "y" : "n"); printMem(&m); printf("\n"); }
        }
        sqlite3VdbeMemRelease(&m);
      }
      makeMem(&m, &aVal[k]);
      { const void *z = sqlite3ValueText(&m, aEnc[e]);
        printf("text %d %s", aEnc[e], z ? "y" : "n"); printMem(&m); printf("\n"); }
      sqlite3VdbeMemRelease(&m);
    }
    makeMem(&m, &aVal[k]); sqlite3VdbeMemNumerify(&m);
    printf("numerify"); printMem(&m); printf("\n"); sqlite3VdbeMemRelease(&m);
    makeMem(&m, &aVal[k]); sqlite3VdbeMemIntegerify(&m);
    printf("integerify"); printMem(&m); printf("\n"); sqlite3VdbeMemRelease(&m);
    makeMem(&m, &aVal[k]); sqlite3VdbeMemRealify(&m);
    printf("realify"); printMem(&m); printf("\n"); sqlite3VdbeMemRelease(&m);
    makeMem(&m, &aVal[k]);
    if( m.flags & (MEM_Real|MEM_IntReal) ){
      sqlite3VdbeIntegerAffinity(&m);
      printf("intaff"); printMem(&m); printf("\n");
    }
    sqlite3VdbeMemRelease(&m);
    makeMem(&m, &aVal[k]);
    printf("numtype %d", sqlite3_value_numeric_type(&m)); printMem(&m); printf("\n");
    sqlite3VdbeMemRelease(&m);
    makeMem(&m, &aVal[k]);
    { u16 t = numericType(&m);
      printf("ntype %d", t);
      if( t & MEM_Int ) printf(" %lld", m.u.i);
      if( t & MEM_Real ){ u64 x; memcpy(&x, &m.u.r, 8); printf(" %016llx", x); }
      printf("\n"); }
    sqlite3VdbeMemRelease(&m);
    for(a=0; a<7; a++){
      for(e=0; e<3; e++){
        if( e==2 && a!=2 && a!=1 ) continue;
        makeMem(&m, &aVal[k]);
        sqlite3VdbeMemCast(&m, aAff[a], aEnc[e]);
        printf("cast %c %d", aAff[a], aEnc[e]); printMem(&m); printf("\n");
        sqlite3VdbeMemRelease(&m);
        makeMem(&m, &aVal[k]);
        sqlite3ValueApplyAffinity(&m, aAff[a], aEnc[e]);
        printf("aff %c %d", aAff[a], aEnc[e]); printMem(&m); printf("\n");
        sqlite3VdbeMemRelease(&m);
      }
    }
  }
}

static int sgn(int x){ return x<0 ? -1 : x>0; }

static void comparisons(void){
  CollSeq *aColl[4];
  int i, j, c;
  aColl[0] = 0;
  aColl[1] = sqlite3FindCollSeq(db, SQLITE_UTF8, "BINARY", 0);
  aColl[2] = sqlite3FindCollSeq(db, SQLITE_UTF8, "NOCASE", 0);
  aColl[3] = sqlite3FindCollSeq(db, SQLITE_UTF8, "RTRIM", 0);
  for(i=0; i<nVal; i++){
    for(j=0; j<nVal; j++){
      Mem a, b;
      /* Every pair of numbers (the int/real boundaries), a fifth of the rest. */
      int num = aVal[i].eType<=2 && aVal[j].eType<=2;
      if( !num && (i*7+j*3)%5 ) continue;
      makeMem(&a, &aVal[i]);
      makeMem(&b, &aVal[j]);
      printf("cmp %d %d", i, j);
      for(c=0; c<4; c++) printf(" %d", sgn(sqlite3MemCompare(&a, &b, aColl[c])));
      printf("\n");
      sqlite3VdbeMemRelease(&a);
      sqlite3VdbeMemRelease(&b);
    }
  }
}

/* ------------------------------------------------------------------ */
/* Records                                                             */
/* ------------------------------------------------------------------ */

#define NREC 120
static unsigned char *apRec[NREC];
static int anRec[NREC];

static void bindVal(sqlite3_stmt *p, int i, Val *v){
  switch( v->eType ){
    case 1: sqlite3_bind_int64(p, i, v->i); break;
    case 2: sqlite3_bind_double(p, i, v->r); break;
    case 3:
      if( v->enc==SQLITE_UTF8 ) sqlite3_bind_text(p, i, (char*)v->z, v->n, SQLITE_TRANSIENT);
      else if( v->enc==SQLITE_UTF16LE ) sqlite3_bind_text16(p, i, v->z, v->n, SQLITE_TRANSIENT);
      else sqlite3_bind_text64(p, i, (char*)v->z, v->n, SQLITE_TRANSIENT, SQLITE_UTF16BE);
      break;
    case 4: sqlite3_bind_blob(p, i, v->z, v->n, SQLITE_TRANSIENT); break;
    case 5: sqlite3_bind_null(p, i); break;
    case 6: sqlite3_bind_zeroblob(p, i, v->n); break;
  }
}

static int aRow[NREC][6];
static int aZeroLen[3];          /* NULL, 0 and 1: serial types 0, 8, 9 */

static void records(int enc){
  sqlite3 *db2;
  sqlite3_stmt *pIns;
  int r, c, nRec = 0, i, j, cfg;
  Btree *p;
  BtCursor *pCur;
  int res;
  static const char *azEnc[] = { 0, "UTF-8", "UTF-16le", "UTF-16be" };
  char zSql[100];
  sqlite3_open(":memory:", &db2);
  sqlite3_snprintf(sizeof(zSql), zSql, "PRAGMA encoding='%s'", azEnc[enc]);
  sqlite3_exec(db2, zSql, 0, 0, 0);
  sqlite3_exec(db2, "CREATE TABLE t(a INT, b TEXT, c BLOB, d REAL, e NUMERIC, f)", 0, 0, 0);
  sqlite3_prepare_v2(db2, "INSERT INTO t VALUES(?,?,?,?,?,?)", -1, &pIns, 0);
  printf("records %d\n", enc);
  for(r=0; r<NREC; r++){
    int mode = r<20 ? 0 : (int)rndN(4), from = 1 + (int)rndN(6);
    printf("row %d", r+1);
    for(c=1; c<=6; c++){
      int k = rndN(nVal);
      /* Mode 1: a copy of an earlier row from column `from` on.  Mode 2:
      ** the same, with NULL, 0 or 1 from there on (fields with no body,
      ** so records end right after the last bodied field). */
      if( mode==1 && c<from ) k = aRow[rndN(r)][c-1];
      if( mode==2 ){
        if( c<from ) k = aRow[rndN(r)][c-1];
        else k = aZeroLen[rndN(3)];
      }
      if( mode==3 && c>1 ) k = aZeroLen[rndN(3)];
      aRow[r][c-1] = k;
      printf(" %d", k);
      bindVal(pIns, c, &aVal[k]);
    }
    if( sqlite3_step(pIns)!=SQLITE_DONE ){ printf(" err %s", sqlite3_errmsg(db2)); }
    sqlite3_reset(pIns);
    printf("\n");
  }
  sqlite3_finalize(pIns);
  /* Read the records back from the table's b-tree (root page 2). */
  p = db2->aDb[0].pBt;
  sqlite3BtreeEnter(p);
  sqlite3BtreeBeginTrans(p, 0, 0);
  pCur = malloc(sqlite3BtreeCursorSize());
  sqlite3BtreeCursorZero(pCur);
  sqlite3BtreeCursor(p, 2, 0, 0, pCur);
  sqlite3BtreeFirst(pCur, &res);
  while( !sqlite3BtreeEof(pCur) && nRec<NREC ){
    u32 n = sqlite3BtreePayloadSize(pCur);
    apRec[nRec] = malloc(n+1);
    sqlite3BtreePayload(pCur, 0, n, apRec[nRec]);
    anRec[nRec] = n;
    printf("rec %lld ", sqlite3BtreeIntegerKey(pCur)); hex(apRec[nRec], n); printf("\n");
    nRec++;
    sqlite3BtreeNext(pCur, 0);
  }
  sqlite3BtreeCloseCursor(pCur);
  free(pCur);
  sqlite3BtreeCommit(p);
  sqlite3BtreeLeave(p);

  /* Compare records with unpacked keys. */
  for(cfg=0; cfg<24; cfg++){
    KeyInfo *pKI = sqlite3KeyInfoAlloc(db2, 6, 0);
    UnpackedRecord *pRec = sqlite3VdbeAllocUnpackedRecord(pKI);
    int f;
    printf("keyinfo %d", cfg);
    for(f=0; f<6; f++){
      int cc = rndN(4), sf = rndN(4)==0 ? rndN(4) : 0;
      if( cfg<4 ){ cc = 0; sf = 0; }
      switch( cc ){
        case 0: pKI->aColl[f] = 0; break;
        case 1: pKI->aColl[f] = sqlite3FindCollSeq(db2, ENC(db2), "BINARY", 0); break;
        case 2: pKI->aColl[f] = sqlite3FindCollSeq(db2, SQLITE_UTF8, "NOCASE", 0); break;
        case 3: pKI->aColl[f] = sqlite3FindCollSeq(db2, SQLITE_UTF8, "RTRIM", 0); break;
      }
      pKI->aSortFlags[f] = (u8)sf;
      printf(" %d:%d", cc, sf);
    }
    printf("\n");
    for(i=0; i<nRec; i++){
      for(j=0; j<nRec; j++){
        int nField, dflt, rc1, rc2, e1, e2;
        RecordCompare xCmp;
        if( rndN(40) ) continue;
        nField = 1 + rndN(6);
        dflt = (int)rndN(3) - 1;
        pRec->nField = pKI->nKeyField + 1;
        sqlite3VdbeRecordUnpack(anRec[j], apRec[j], pRec);
        if( nField < pRec->nField ) pRec->nField = nField;
        pRec->default_rc = dflt;
        pRec->errCode = 0;
        rc1 = sqlite3VdbeRecordCompare(anRec[i], apRec[i], pRec);
        e1 = pRec->errCode;
        pRec->errCode = 0;
        xCmp = sqlite3VdbeFindCompare(pRec);
        rc2 = xCmp(anRec[i], apRec[i], pRec);
        e2 = pRec->errCode;
        printf("rc %d %d %d %d %d %d %d %d\n", i, j, nField, dflt,
               sgn(rc1), e1, sgn(rc2), e2);
      }
    }
    sqlite3DbFree(db2, pRec);
    sqlite3KeyInfoUnref(pKI);
  }
  for(i=0; i<nRec; i++) free(apRec[i]);
  sqlite3_close(db2);
}

/* Records of 70 columns whose header sizes cross 127 bytes, where the
** header-size varint grows to two bytes.  Columns before L hold one of the
** 58-byte values (two-byte serial types), the rest short ones. */
#define NWIDE 70
static void wide(int enc){
  sqlite3 *db2;
  sqlite3_stmt *pIns;
  Btree *p;
  BtCursor *pCur;
  int r, c, res, aLong[8], nLong = 0, k;
  char zSql[600];
  static const char *azEnc[] = { 0, "UTF-8", "UTF-16le", "UTF-16be" };
  for(k=0; k<nVal; k++){
    if( aVal[k].n==58 && (aVal[k].eType==3 || aVal[k].eType==4) ) aLong[nLong++] = k;
  }
  sqlite3_open(":memory:", &db2);
  sqlite3_snprintf(sizeof(zSql), zSql, "PRAGMA encoding='%s'", azEnc[enc]);
  sqlite3_exec(db2, zSql, 0, 0, 0);
  strcpy(zSql, "CREATE TABLE w(c0");
  for(c=1; c<NWIDE; c++) sqlite3_snprintf(20, zSql+strlen(zSql), ",c%d", c);
  strcat(zSql, ")");
  sqlite3_exec(db2, zSql, 0, 0, 0);
  strcpy(zSql, "INSERT INTO w VALUES(?");
  for(c=1; c<NWIDE; c++) strcat(zSql, ",?");
  strcat(zSql, ")");
  sqlite3_prepare_v2(db2, zSql, -1, &pIns, 0);
  printf("wide %d\n", enc);
  for(r=0; r<24; r++){
    int L = r<16 ? 50 + r : (int)rndN(NWIDE+1);
    printf("wrow %d", r+1);
    for(c=0; c<NWIDE; c++){
      k = c<L ? aLong[rndN(nLong)] : (int)rndN(nVal);
      if( c>=L && aVal[k].n>=58 ) k = aZeroLen[0];
      printf(" %d", k);
      bindVal(pIns, c+1, &aVal[k]);
    }
    if( sqlite3_step(pIns)!=SQLITE_DONE ) printf(" err %s", sqlite3_errmsg(db2));
    sqlite3_reset(pIns);
    printf("\n");
  }
  sqlite3_finalize(pIns);
  p = db2->aDb[0].pBt;
  sqlite3BtreeEnter(p);
  sqlite3BtreeBeginTrans(p, 0, 0);
  pCur = malloc(sqlite3BtreeCursorSize());
  sqlite3BtreeCursorZero(pCur);
  sqlite3BtreeCursor(p, 2, 0, 0, pCur);
  sqlite3BtreeFirst(pCur, &res);
  while( !sqlite3BtreeEof(pCur) ){
    u32 n = sqlite3BtreePayloadSize(pCur);
    unsigned char *a = malloc(n+1);
    sqlite3BtreePayload(pCur, 0, n, a);
    printf("wrec %lld ", sqlite3BtreeIntegerKey(pCur)); hex(a, n); printf("\n");
    free(a);
    sqlite3BtreeNext(pCur, 0);
  }
  sqlite3BtreeCloseCursor(pCur);
  free(pCur);
  sqlite3BtreeCommit(p);
  sqlite3BtreeLeave(p);
  sqlite3_close(db2);
}

int main(void){
  sqlite3_open(":memory:", &db);
  buildValues();
  { int k;
    for(k=0; k<nVal; k++){
      if( aVal[k].eType==5 ) aZeroLen[0] = k;
      if( aVal[k].eType==1 && aVal[k].i==0 ) aZeroLen[1] = k;
      if( aVal[k].eType==1 && aVal[k].i==1 ) aZeroLen[2] = k;
    }
  }
  values();
  comparisons();
  records(SQLITE_UTF8);
  records(SQLITE_UTF16LE);
  records(SQLITE_UTF16BE);
  wide(SQLITE_UTF8);
  wide(SQLITE_UTF16BE);
  sqlite3_close(db);
  return 0;
}
