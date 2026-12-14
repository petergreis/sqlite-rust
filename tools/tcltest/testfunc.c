/* The SQL functions testfixture installs in every connection
** (src/test_func.c, autoinstall_test_functions), for the harness: the
** ones whose results do not hang on when the library frees a value
** (test_destructor*, test_agg_errmsg16 are left out).  Included by
** server.c; crates/tcltest/src/testfunc.rs is the port's twin.
*/

static void randStr(sqlite3_context *context, int argc, sqlite3_value **argv){
  static const unsigned char zSrc[] =
     "abcdefghijklmnopqrstuvwxyz"
     "ABCDEFGHIJKLMNOPQRSTUVWXYZ"
     "0123456789"
     ".-!,:*^+=_|?/<> ";
  int iMin, iMax, n, r, i;
  unsigned char zBuf[1000];
  (void)argc;
  iMin = sqlite3_value_int(argv[0]);
  if( iMin<0 ) iMin = 0;
  if( iMin>=(int)sizeof(zBuf) ) iMin = sizeof(zBuf)-1;
  iMax = sqlite3_value_int(argv[1]);
  if( iMax<iMin ) iMax = iMin;
  if( iMax>=(int)sizeof(zBuf) ) iMax = sizeof(zBuf)-1;
  n = iMin;
  if( iMax>iMin ){
    sqlite3_randomness(sizeof(r), &r);
    r &= 0x7fffffff;
    n += r%(iMax + 1 - iMin);
  }
  sqlite3_randomness(n, zBuf);
  for(i=0; i<n; i++){
    zBuf[i] = zSrc[zBuf[i]%(sizeof(zSrc)-1)];
  }
  zBuf[n] = 0;
  sqlite3_result_text(context, (char*)zBuf, n, SQLITE_TRANSIENT);
}

static void tfFree(void *p){ sqlite3_free(p); }
static void test_auxdata(sqlite3_context *pCtx, int nArg, sqlite3_value **argv){
  int i;
  char *zRet = sqlite3_malloc(nArg*2);
  if( !zRet ) return;
  memset(zRet, 0, nArg*2);
  for(i=0; i<nArg; i++){
    char const *z = (char*)sqlite3_value_text(argv[i]);
    if( z ){
      int n;
      char *zAux = sqlite3_get_auxdata(pCtx, i);
      zRet[i*2] = zAux ? '1' : '0';
      n = (int)strlen(z) + 1;
      zAux = sqlite3_malloc(n);
      if( zAux ){
        memcpy(zAux, z, n);
        sqlite3_set_auxdata(pCtx, i, zAux, tfFree);
      }
      zRet[i*2+1] = ' ';
    }
  }
  sqlite3_result_text(pCtx, zRet, 2*nArg-1, tfFree);
}

static void test_error(sqlite3_context *pCtx, int nArg, sqlite3_value **argv){
  sqlite3_result_error(pCtx, (char*)sqlite3_value_text(argv[0]), -1);
  if( nArg==2 ){
    sqlite3_result_error_code(pCtx, sqlite3_value_int(argv[1]));
  }
}

static void counterFunc(sqlite3_context *pCtx, int nArg, sqlite3_value **argv){
  int *pCounter = (int*)sqlite3_get_auxdata(pCtx, 0);
  (void)nArg;
  if( pCounter==0 ){
    pCounter = sqlite3_malloc( sizeof(*pCounter) );
    if( pCounter==0 ){
      sqlite3_result_error_nomem(pCtx);
      return;
    }
    *pCounter = sqlite3_value_int(argv[0]);
    sqlite3_set_auxdata(pCtx, 0, pCounter, sqlite3_free);
  }else{
    ++*pCounter;
  }
  sqlite3_result_int(pCtx, *pCounter);
}

static void test_isolation(sqlite3_context *pCtx, int nArg, sqlite3_value **argv){
  (void)nArg;
  sqlite3_value_text16(argv[0]);
  sqlite3_value_text(argv[0]);
  sqlite3_value_text16(argv[0]);
  sqlite3_value_text(argv[0]);
  sqlite3_result_value(pCtx, argv[1]);
}

static void test_eval(sqlite3_context *pCtx, int nArg, sqlite3_value **argv){
  sqlite3_stmt *pStmt;
  int rc;
  sqlite3 *db = sqlite3_context_db_handle(pCtx);
  const char *zSql;
  static const char zTag[] = "test_eval()";
  (void)nArg;
  if( sqlite3_get_clientdata(db, zTag) ){
    sqlite3_result_error(pCtx, "nested test_eval()", -1);
    return;
  }
  zSql = (char*)sqlite3_value_text(argv[0]);
  sqlite3_set_clientdata(db, zTag, &rc, 0);
  rc = sqlite3_prepare_v2(db, zSql, -1, &pStmt, 0);
  if( rc==SQLITE_OK ){
    rc = sqlite3_step(pStmt);
    if( rc==SQLITE_ROW ){
      sqlite3_result_value(pCtx, sqlite3_column_value(pStmt, 0));
    }
    rc = sqlite3_finalize(pStmt);
  }
  sqlite3_set_clientdata(db, zTag, 0, 0);
  if( rc ){
    char *zErr;
    zErr = sqlite3_mprintf("sqlite3_prepare_v2() error: %s",sqlite3_errmsg(db));
    sqlite3_result_text(pCtx, zErr, -1, sqlite3_free);
    sqlite3_result_error_code(pCtx, rc);
  }
}

static int testHexChar(char c){
  if( c>='0' && c<='9' ) return c - '0';
  if( c>='a' && c<='f' ) return c - 'a' + 10;
  if( c>='A' && c<='F' ) return c - 'A' + 10;
  return 0;
}
static void testHexToBin(const char *zIn, char *zOut){
  while( zIn[0] && zIn[1] ){
    *(zOut++) = (testHexChar(zIn[0])<<4) + testHexChar(zIn[1]);
    zIn += 2;
  }
}
/* hex_to_utf8 (enc 0), hex_to_utf16be (1), hex_to_utf16le (2) */
static void testHexTo(sqlite3_context *pCtx, int nArg, sqlite3_value **argv){
  int enc = *(int*)sqlite3_user_data(pCtx);
  int n;
  const char *zIn;
  char *zOut;
  (void)nArg;
  n = sqlite3_value_bytes(argv[0]);
  zIn = (const char*)sqlite3_value_text(argv[0]);
  zOut = sqlite3_malloc( n/2 );
  if( zOut==0 ){
    sqlite3_result_error_nomem(pCtx);
    return;
  }
  testHexToBin(zIn, zOut);
  switch( enc ){
    case 0: sqlite3_result_text(pCtx, zOut, n/2, sqlite3_free); break;
    case 1: sqlite3_result_text16be(pCtx, zOut, n/2, sqlite3_free); break;
    default: sqlite3_result_text16le(pCtx, zOut, n/2, sqlite3_free); break;
  }
}

static void real2hex(sqlite3_context *context, int argc, sqlite3_value **argv){
  union { sqlite3_uint64 i; double r; unsigned char x[8]; } v;
  char zOut[20];
  int i;
  int bigEndian;
  (void)argc;
  v.i = 1;
  bigEndian = v.x[0]==0;
  v.r = sqlite3_value_double(argv[0]);
  for(i=0; i<8; i++){
    if( bigEndian ){
      zOut[i*2]   = "0123456789abcdef"[v.x[i]>>4];
      zOut[i*2+1] = "0123456789abcdef"[v.x[i]&0xf];
    }else{
      zOut[14-i*2]   = "0123456789abcdef"[v.x[i]>>4];
      zOut[14-i*2+1] = "0123456789abcdef"[v.x[i]&0xf];
    }
  }
  zOut[16] = 0;
  sqlite3_result_text(context, zOut, -1, SQLITE_TRANSIENT);
}

/* sqlite3GetVarint */
static int tfVarint(const unsigned char *p, sqlite3_uint64 *v){
  sqlite3_uint64 x = 0;
  int i;
  for(i=0; i<8; i++){
    x = (x<<7) | (p[i]&0x7f);
    if( (p[i]&0x80)==0 ){ *v = x; return i+1; }
  }
  x = (x<<8) | p[8];
  *v = x;
  return 9;
}
static int tfSerialLen(sqlite3_uint64 t){
  static const unsigned char aLen[] = {0,1,2,3,4,6,8,8,0,0,0,0};
  if( t>=12 ) return (int)((t-12)/2);
  return aLen[t];
}
/* The encoding of the main database ("PRAGMA encoding"): 1 UTF-8, 2
** UTF-16le, 3 UTF-16be. */
static int tfEnc(sqlite3 *db){
  sqlite3_stmt *p = 0;
  int enc = 1;
  if( sqlite3_prepare_v2(db, "PRAGMA main.encoding", -1, &p, 0)==SQLITE_OK
   && sqlite3_step(p)==SQLITE_ROW ){
    const char *z = (const char*)sqlite3_column_text(p, 0);
    if( z && strcmp(z, "UTF-16le")==0 ) enc = 2;
    if( z && strcmp(z, "UTF-16be")==0 ) enc = 3;
  }
  sqlite3_finalize(p);
  return enc;
}
/* Field iField of record pRec (type and pointer), as test_extract and
** test_decode read it: the value is set as the result of pCtx (enc is the
** text encoding), or appended to frame pO as a tagged word. */
static void tfField(sqlite3_context *pCtx, Frame *pO, int enc,
                    sqlite3_uint64 t, const unsigned char *b){
  sqlite3_int64 v = 0;
  int n = tfSerialLen(t);
  if( t>=1 && t<=6 ){
    v = (signed char)b[0];
    for(int i=1; i<n; i++) v = (v<<8) | b[i];
  }else if( t==8 ){
    v = 0;
  }else if( t==9 ){
    v = 1;
  }
  if( t==0 || t==10 || t==11 ){
    if( pCtx ) sqlite3_result_null(pCtx); else fr_str(pO, "n");
  }else if( t==7 ){
    sqlite3_uint64 x = 0; double r;
    for(int i=0; i<8; i++) x = (x<<8) | b[i];
    memcpy(&r, &x, 8);
    if( pCtx ) sqlite3_result_double(pCtx, r); else fr_real(pO, r);
  }else if( t<=9 ){
    if( pCtx ) sqlite3_result_int64(pCtx, v); else { char z[40]; snprintf(z, sizeof z, "i%lld", v); fr_str(pO, z); }
  }else if( t&1 ){
    if( pCtx ){
      if( enc==1 ) sqlite3_result_text(pCtx, (const char*)b, n, SQLITE_TRANSIENT);
      else if( enc==2 ) sqlite3_result_text16le(pCtx, b, n, SQLITE_TRANSIENT);
      else sqlite3_result_text16be(pCtx, b, n, SQLITE_TRANSIENT);
    }else{
      /* (As sqlite3_value_text: UTF-8.) */
      if( enc==1 ){
        fr_tagged(pO, 't', b, n);
      }else{
        char *z = malloc(n*2+1);
        int k = 0;
        for(int i=0; i+1<n; i+=2){
          unsigned c = enc==2 ? (b[i] | (b[i+1]<<8)) : ((b[i]<<8) | b[i+1]);
          if( c>=0xd800 && c<0xdc00 && i+3<n ){
            unsigned c2 = enc==2 ? (b[i+2] | (b[i+3]<<8)) : ((b[i+2]<<8) | b[i+3]);
            c = 0x10000 + ((c&0x3ff)<<10) + (c2&0x3ff);
            i += 2;
          }
          if( c<0x80 ){ z[k++] = c; }
          else if( c<0x800 ){ z[k++] = 0xc0|(c>>6); z[k++] = 0x80|(c&0x3f); }
          else if( c<0x10000 ){ z[k++] = 0xe0|(c>>12); z[k++] = 0x80|((c>>6)&0x3f); z[k++] = 0x80|(c&0x3f); }
          else { z[k++] = 0xf0|(c>>18); z[k++] = 0x80|((c>>12)&0x3f); z[k++] = 0x80|((c>>6)&0x3f); z[k++] = 0x80|(c&0x3f); }
        }
        fr_tagged(pO, 't', z, k);
        free(z);
      }
    }
  }else{
    if( pCtx ) sqlite3_result_blob(pCtx, b, n, SQLITE_TRANSIENT); else fr_tagged(pO, 'b', b, n);
  }
}

static void test_extract(sqlite3_context *context, int argc, sqlite3_value **argv){
  const unsigned char *pRec;
  const unsigned char *pEndHdr, *pHdr, *pBody;
  sqlite3_uint64 nHdr;
  int iIdx, iCurrent;
  int enc = tfEnc(sqlite3_context_db_handle(context));
  (void)argc;
  pRec = sqlite3_value_blob(argv[0]);
  iIdx = sqlite3_value_int(argv[1]);
  pHdr = pRec + tfVarint(pRec, &nHdr);
  pBody = pEndHdr = &pRec[nHdr];
  for(iCurrent=0; pHdr<pEndHdr && iCurrent<=iIdx; iCurrent++){
    sqlite3_uint64 iSerialType;
    pHdr += tfVarint(pHdr, &iSerialType);
    if( iCurrent==iIdx ) tfField(context, 0, enc, iSerialType, pBody);
    pBody += tfSerialLen(iSerialType);
  }
}

/* test_decode: the TCL list is made by the interpreter ("tcl list
** WORD..."), as Tcl_ListObjAppendElement and Tcl_NewDoubleObj do it. */
static void test_decode(sqlite3_context *context, int argc, sqlite3_value **argv){
  const unsigned char *pRec;
  const unsigned char *pEndHdr, *pHdr, *pBody;
  sqlite3_uint64 nHdr;
  Frame o = {0}, r = {0};
  int enc = tfEnc(sqlite3_context_db_handle(context));
  (void)argc;
  pRec = sqlite3_value_blob(argv[0]);
  pHdr = pRec + tfVarint(pRec, &nHdr);
  pBody = pEndHdr = &pRec[nHdr];
  fr_str(&o, "tcl"); fr_str(&o, "list");
  while( pHdr<pEndHdr ){
    sqlite3_uint64 iSerialType;
    pHdr += tfVarint(pHdr, &iSerialType);
    tfField(0, &o, enc, iSerialType, pBody);
    pBody += tfSerialLen(iSerialType);
  }
  send(&o); fr_free(&o);
  if( serve(&r) && r.n>1 ){
    sqlite3_result_text(context, r.z[1]+1, r.len[1]-1, SQLITE_TRANSIENT);
  }
  fr_free(&r);
}

static void test_zeroblob(sqlite3_context *context, int argc, sqlite3_value **argv){
  (void)argc;
  sqlite3_result_zeroblob(context, sqlite3_value_int(argv[0]));
}
static void test_getsubtype(sqlite3_context *context, int argc, sqlite3_value **argv){
  (void)argc;
  sqlite3_result_int(context, (int)sqlite3_value_subtype(argv[0]));
}
static void test_frombind(sqlite3_context *context, int argc, sqlite3_value **argv){
  sqlite3_uint64 m = 0;
  int i;
  for(i=0; i<argc && i<63; i++){
    if( sqlite3_value_frombind(argv[i]) ) m |= ((sqlite3_uint64)1)<<i;
  }
  sqlite3_result_int64(context, (sqlite3_int64)m);
}
static void test_setsubtype(sqlite3_context *context, int argc, sqlite3_value **argv){
  (void)argc;
  sqlite3_result_value(context, argv[0]);
  sqlite3_result_subtype(context, (unsigned int)sqlite3_value_int(argv[1]));
}

static int registerTestFunctions(sqlite3 *db, char **pzErrMsg, const sqlite3_api_routines *pThunk){
  static int aEnc[] = {0, 1, 2};
  static const struct {
     char *zName;
     signed char nArg;
     unsigned int eTextRep;
     void (*xFunc)(sqlite3_context*,int,sqlite3_value **);
     void *pArg;
  } aFuncs[] = {
    { "randstr",               2, SQLITE_UTF8, randStr, 0 },
    { "hex_to_utf16be",        1, SQLITE_UTF8, testHexTo, &aEnc[1] },
    { "hex_to_utf16le",        1, SQLITE_UTF8, testHexTo, &aEnc[2] },
    { "hex_to_utf8",           1, SQLITE_UTF8, testHexTo, &aEnc[0] },
    { "test_auxdata",         -1, SQLITE_UTF8, test_auxdata, 0 },
    { "test_error",            1, SQLITE_UTF8, test_error, 0 },
    { "test_error",            2, SQLITE_UTF8, test_error, 0 },
    { "test_eval",             1, SQLITE_UTF8, test_eval, 0 },
    { "test_isolation",        2, SQLITE_UTF8, test_isolation, 0 },
    { "test_counter",          1, SQLITE_UTF8, counterFunc, 0 },
    { "real2hex",              1, SQLITE_UTF8, real2hex, 0 },
    { "test_decode",           1, SQLITE_UTF8, test_decode, 0 },
    { "test_extract",          2, SQLITE_UTF8, test_extract, 0 },
    { "test_zeroblob",  1, SQLITE_UTF8|SQLITE_DETERMINISTIC, test_zeroblob, 0 },
    { "test_getsubtype",       1, SQLITE_UTF8, test_getsubtype, 0 },
    { "test_setsubtype",       2, SQLITE_UTF8|SQLITE_RESULT_SUBTYPE, test_setsubtype, 0 },
    { "test_frombind",        -1, SQLITE_UTF8, test_frombind, 0 },
  };
  (void)pzErrMsg; (void)pThunk;
  for(unsigned i=0; i<sizeof(aFuncs)/sizeof(aFuncs[0]); i++){
    sqlite3_create_function(db, aFuncs[i].zName, aFuncs[i].nArg,
        aFuncs[i].eTextRep, aFuncs[i].pArg, aFuncs[i].xFunc, 0, 0);
  }
  return SQLITE_OK;
}

/* rankfunc of test_func.c: install_fts3_rank_function. */
static void tfRankFunc(sqlite3_context *pCtx, int nVal, sqlite3_value **apVal){
  int *aMatchinfo;
  int nMatchinfo;
  int nCol = 0;
  int nPhrase = 0;
  int iPhrase;
  double score = 0.0;
  if( nVal<1 ) goto wrong_number_args;
  aMatchinfo = (int*)sqlite3_value_blob(apVal[0]);
  nMatchinfo = sqlite3_value_bytes(apVal[0]) / sizeof(int);
  if( nMatchinfo>=2 ){
    nPhrase = aMatchinfo[0];
    nCol = aMatchinfo[1];
  }
  if( nMatchinfo!=(2+3*nCol*nPhrase) ){
    sqlite3_result_error(pCtx,
        "invalid matchinfo blob passed to function rank()", -1);
    return;
  }
  if( nVal!=(1+nCol) ) goto wrong_number_args;
  for(iPhrase=0; iPhrase<nPhrase; iPhrase++){
    int iCol;
    int *aPhraseinfo = &aMatchinfo[2 + iPhrase*nCol*3];
    for(iCol=0; iCol<nCol; iCol++){
      int nHitCount = aPhraseinfo[3*iCol];
      int nGlobalHitCount = aPhraseinfo[3*iCol+1];
      double weight = sqlite3_value_double(apVal[iCol+1]);
      if( nHitCount>0 ){
        score += ((double)nHitCount / (double)nGlobalHitCount) * weight;
      }
    }
  }
  sqlite3_result_double(pCtx, score);
  return;
wrong_number_args:
  sqlite3_result_error(pCtx, "wrong number of arguments to function rank()", -1);
}
