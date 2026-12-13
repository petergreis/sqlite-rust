/* The SQL functions of testfixture's "sqlite3_create_function DB"
** (test_create_function in src/test1.c), for the harness, copied from
** there.  Left out: inttoptr() (it makes pointers for carray(), which
** the harness does not have).  Included by server.c;
** crates/tcltest/src/test1func.rs is the port's twin.
*/

static void t1_ifnullFunc(sqlite3_context *context, int argc, sqlite3_value **argv){
  int i;
  for(i=0; i<argc; i++){
    if( SQLITE_NULL!=sqlite3_value_type(argv[i]) ){
      int n = sqlite3_value_bytes(argv[i]);
      sqlite3_result_text(context, (char*)sqlite3_value_text(argv[i]),
          n, SQLITE_TRANSIENT);
      break;
    }
  }
}

static void hex8Func(sqlite3_context *p, int argc, sqlite3_value **argv){
  const unsigned char *z;
  int i;
  char zBuf[200];
  (void)argc;
  z = sqlite3_value_text(argv[0]);
  for(i=0; i<(int)sizeof(zBuf)/2 - 2 && z[i]; i++){
    sqlite3_snprintf(sizeof(zBuf)-i*2, &zBuf[i*2], "%02x", z[i]);
  }
  zBuf[i*2] = 0;
  sqlite3_result_text(p, (char*)zBuf, -1, SQLITE_TRANSIENT);
}

static void hex16Func(sqlite3_context *p, int argc, sqlite3_value **argv){
  const unsigned short int *z;
  int i;
  char zBuf[400];
  (void)argc;
  z = sqlite3_value_text16(argv[0]);
  for(i=0; i<(int)sizeof(zBuf)/4 - 4 && z[i]; i++){
    sqlite3_snprintf(sizeof(zBuf)-i*4, &zBuf[i*4],"%04x", z[i]&0xff);
  }
  zBuf[i*4] = 0;
  sqlite3_result_text(p, (char*)zBuf, -1, SQLITE_TRANSIENT);
}

struct t1dstr { int nAlloc; int nUsed; char *z; };
static void t1dstrAppend(struct t1dstr *p, const char *z, int divider){
  int n = (int)strlen(z);
  if( p->nUsed + n + 2 > p->nAlloc ){
    char *zNew;
    p->nAlloc = p->nAlloc*2 + n + 200;
    zNew = sqlite3_realloc(p->z, p->nAlloc);
    if( zNew==0 ){
      sqlite3_free(p->z);
      memset(p, 0, sizeof(*p));
      return;
    }
    p->z = zNew;
  }
  if( divider && p->nUsed>0 ){
    p->z[p->nUsed++] = divider;
  }
  memcpy(&p->z[p->nUsed], z, n+1);
  p->nUsed += n;
}
static int t1execFuncCallback(void *pData, int argc, char **argv, char **NotUsed){
  struct t1dstr *p = (struct t1dstr*)pData;
  int i;
  (void)NotUsed;
  for(i=0; i<argc; i++){
    t1dstrAppend(p, argv[i] ? argv[i] : "NULL", ' ');
  }
  return 0;
}
static void t1ExecFunc(sqlite3_context *context, int argc, sqlite3_value **argv){
  struct t1dstr x;
  (void)argc;
  memset(&x, 0, sizeof(x));
  (void)sqlite3_exec((sqlite3*)sqlite3_user_data(context),
      (char*)sqlite3_value_text(argv[0]), t1execFuncCallback, &x, 0);
  sqlite3_result_text(context, x.z, x.nUsed, SQLITE_TRANSIENT);
  sqlite3_free(x.z);
}

static void tkt2213Function(sqlite3_context *context, int argc, sqlite3_value **argv){
  int nText;
  unsigned char const *zText1;
  unsigned char const *zText2;
  unsigned char const *zText3;
  (void)argc;
  nText = sqlite3_value_bytes(argv[0]);
  zText1 = sqlite3_value_text(argv[0]);
  zText2 = sqlite3_value_text(argv[0]);
  zText3 = sqlite3_value_text(argv[0]);
  if( zText1!=zText2 || zText2!=zText3 ){
    sqlite3_result_error(context, "tkt2213 is not fixed", -1);
  }else{
    char *zCopy = (char *)sqlite3_malloc(nText);
    if( zCopy ) memcpy(zCopy, zText1, nText);
    sqlite3_result_text(context, zCopy, nText, sqlite3_free);
  }
}

static void ptrChngFunction(sqlite3_context *context, int argc, sqlite3_value **argv){
  const void *p1, *p2;
  const char *zCmd;
  if( argc!=4 ) return;
  zCmd = (const char*)sqlite3_value_text(argv[1]);
  if( zCmd==0 ) return;
  if( strcmp(zCmd,"text")==0 ){
    p1 = (const void*)sqlite3_value_text(argv[0]);
  }else if( strcmp(zCmd, "text16")==0 ){
    p1 = (const void*)sqlite3_value_text16(argv[0]);
  }else if( strcmp(zCmd, "blob")==0 ){
    p1 = (const void*)sqlite3_value_blob(argv[0]);
  }else{
    return;
  }
  zCmd = (const char*)sqlite3_value_text(argv[2]);
  if( zCmd==0 ) return;
  if( strcmp(zCmd,"bytes")==0 ){
    sqlite3_value_bytes(argv[0]);
  }else if( strcmp(zCmd, "bytes16")==0 ){
    sqlite3_value_bytes16(argv[0]);
  }else if( strcmp(zCmd, "noop")==0 ){
    /* do nothing */
  }else{
    return;
  }
  zCmd = (const char*)sqlite3_value_text(argv[3]);
  if( zCmd==0 ) return;
  if( strcmp(zCmd,"text")==0 ){
    p2 = (const void*)sqlite3_value_text(argv[0]);
  }else if( strcmp(zCmd, "text16")==0 ){
    p2 = (const void*)sqlite3_value_text16(argv[0]);
  }else if( strcmp(zCmd, "blob")==0 ){
    p2 = (const void*)sqlite3_value_blob(argv[0]);
  }else{
    return;
  }
  sqlite3_result_int(context, p1!=p2);
}

static void nondeterministicFunction(sqlite3_context *context, int argc, sqlite3_value **argv){
  static int cnt = 0;
  (void)argc; (void)argv;
  sqlite3_result_int(context, cnt++);
}

static void intrealFunction(sqlite3_context *context, int argc, sqlite3_value **argv){
  sqlite3_int64 v = sqlite3_value_int64(argv[0]);
  (void)argc;
  sqlite3_result_int64(context, v);
  sqlite3_test_control(SQLITE_TESTCTRL_RESULT_INTREAL, context);
}

static void addTextTypeFunction(sqlite3_context *context, int argc, sqlite3_value **argv){
  (void)sqlite3_value_text(argv[0]);
  (void)argc;
  sqlite3_result_value(context, argv[0]);
}
static void addIntTypeFunction(sqlite3_context *context, int argc, sqlite3_value **argv){
  (void)sqlite3_value_int64(argv[0]);
  (void)argc;
  sqlite3_result_value(context, argv[0]);
}
static void addRealTypeFunction(sqlite3_context *context, int argc, sqlite3_value **argv){
  (void)sqlite3_value_double(argv[0]);
  (void)argc;
  sqlite3_result_value(context, argv[0]);
}

static void shellStrtod(sqlite3_context *pCtx, int nVal, sqlite3_value **apVal){
  char *z = (char*)sqlite3_value_text(apVal[0]);
  (void)nVal;
  if( z==0 ) return;
  sqlite3_result_double(pCtx, strtod(z,0));
}
static void shellDtostr(sqlite3_context *pCtx, int nVal, sqlite3_value **apVal){
  double r = sqlite3_value_double(apVal[0]);
  int n = nVal>=2 ? sqlite3_value_int(apVal[1]) : 26;
  char z[400];
  if( n<1 ) n = 1;
  if( n>350 ) n = 350;
  sprintf(z, "%#+.*e", n, r);
  sqlite3_result_text(pCtx, z, -1, SQLITE_TRANSIENT);
}

/* "t1func DB": test_create_function; replies the result code. */
static int t1CreateFunctions(sqlite3 *db){
  static const struct {
    const char *zName; int nArg; int eTextRep;
    void (*xFunc)(sqlite3_context*,int,sqlite3_value**);
  } a[] = {
    { "x_coalesce",     -1, SQLITE_UTF8,                        t1_ifnullFunc },
    { "hex8",            1, SQLITE_UTF8|SQLITE_DETERMINISTIC,   hex8Func },
    { "hex16",           1, SQLITE_UTF16|SQLITE_DETERMINISTIC,  hex16Func },
    { "tkt2213func",     1, SQLITE_ANY,                         tkt2213Function },
    { "pointer_change",  4, SQLITE_ANY,                         ptrChngFunction },
    { "counter1",       -1, SQLITE_UTF8,                        nondeterministicFunction },
    { "counter2",       -1, SQLITE_UTF8|SQLITE_DETERMINISTIC,   nondeterministicFunction },
    { "intreal",         1, SQLITE_UTF8,                        intrealFunction },
    { "add_text_type",   1, SQLITE_UTF8,                        addTextTypeFunction },
    { "add_int_type",    1, SQLITE_UTF8,                        addIntTypeFunction },
    { "add_real_type",   1, SQLITE_UTF8,                        addRealTypeFunction },
    { "strtod",          1, SQLITE_UTF8,                        shellStrtod },
    { "dtostr",          1, SQLITE_UTF8,                        shellDtostr },
    { "dtostr",          2, SQLITE_UTF8,                        shellDtostr },
  };
  int i, rc = SQLITE_OK;
  for(i=0; rc==SQLITE_OK && i<(int)(sizeof(a)/sizeof(a[0])); i++){
    rc = sqlite3_create_function(db, a[i].zName, a[i].nArg, a[i].eTextRep, 0,
                                 a[i].xFunc, 0, 0);
  }
  if( rc==SQLITE_OK ){
    /* sqlite3_create_function16(), as test1.c does */
    static const char zName[] = "x_sqlite_exec";
    unsigned short z16[sizeof(zName)];
    for(i=0; i<(int)sizeof(zName); i++) z16[i] = (unsigned char)zName[i];
    rc = sqlite3_create_function16(db, z16, 1, SQLITE_UTF16, db, t1ExecFunc, 0, 0);
  }
  return rc;
}
