/*
** A C program using the C interface of crates/capi.  Its output is compared
** with what the same program prints when linked with C SQLite
** (tests/data/capi.expected, made with tools/capi/record.sh).
**
** usage: capi_test <scratch directory>
*/
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "sqlite3.h"

static const char *zDir;
static char zPath[4096];

static const char *path(const char *zName){
  snprintf(zPath, sizeof(zPath), "%s/%s", zDir, zName);
  return zPath;
}

static int rowCb(void *pArg, int n, char **azVal, char **azCol){
  int i;
  printf("  %s:", (const char*)pArg);
  for(i=0; i<n; i++){
    printf(" %s=%s", azCol[i], azVal[i] ? azVal[i] : "NULL");
  }
  printf("\n");
  return 0;
}

static void exec(sqlite3 *db, const char *zSql){
  char *zErr = 0;
  int rc = sqlite3_exec(db, zSql, rowCb, (void*)"row", &zErr);
  printf("exec [%s] -> %d%s%s\n", zSql, rc, zErr ? " " : "", zErr ? zErr : "");
  sqlite3_free(zErr);
}

static void query(sqlite3 *db, const char *zSql){
  sqlite3_stmt *pStmt = 0;
  const char *zTail = 0;
  int rc = sqlite3_prepare_v2(db, zSql, -1, &pStmt, &zTail);
  int i, n;
  printf("query [%s] prepare -> %d tail=[%s]\n", zSql, rc, zTail ? zTail : "");
  if( rc ){ printf("  errmsg: %s\n", sqlite3_errmsg(db)); return; }
  if( pStmt==0 ) return;
  n = sqlite3_column_count(pStmt);
  for(i=0; i<n; i++){
    const char *zDecl = sqlite3_column_decltype(pStmt, i);
    printf("  col %d: %s %s\n", i, sqlite3_column_name(pStmt, i), zDecl ? zDecl : "-");
  }
  while( (rc = sqlite3_step(pStmt))==SQLITE_ROW ){
    printf("  row:");
    for(i=0; i<n; i++){
      switch( sqlite3_column_type(pStmt, i) ){
        case SQLITE_INTEGER:
          printf(" i:%lld", sqlite3_column_int64(pStmt, i)); break;
        case SQLITE_FLOAT:
          printf(" f:%.17g", sqlite3_column_double(pStmt, i)); break;
        case SQLITE_TEXT:
          printf(" t:%s(%d)", sqlite3_column_text(pStmt, i), sqlite3_column_bytes(pStmt, i));
          break;
        case SQLITE_BLOB: {
          const unsigned char *a = sqlite3_column_blob(pStmt, i);
          int k, nb = sqlite3_column_bytes(pStmt, i);
          printf(" b:");
          for(k=0; k<nb; k++) printf("%02x", a[k]);
          break;
        }
        default:
          printf(" null"); break;
      }
    }
    printf("\n");
  }
  printf("  step -> %d", rc);
  rc = sqlite3_finalize(pStmt);
  printf(", finalize -> %d", rc);
  if( rc ) printf(" (%s)", sqlite3_errmsg(db));
  printf("\n");
}

/* Application-defined functions */
static void halfFunc(sqlite3_context *ctx, int argc, sqlite3_value **argv){
  (void)argc;
  if( sqlite3_value_type(argv[0])==SQLITE_NULL ){
    sqlite3_result_null(ctx);
  }else{
    sqlite3_result_double(ctx, sqlite3_value_double(argv[0])/2.0);
  }
}
static void tagFunc(sqlite3_context *ctx, int argc, sqlite3_value **argv){
  char buf[200];
  const char *zTag = (const char*)sqlite3_user_data(ctx);
  int i;
  int n = snprintf(buf, sizeof(buf), "%s", zTag);
  for(i=0; i<argc; i++){
    const unsigned char *z = sqlite3_value_text(argv[i]);
    n += snprintf(buf+n, sizeof(buf)-n, "|%s:%d", z ? (const char*)z : "NULL",
                  sqlite3_value_bytes(argv[i]));
  }
  sqlite3_result_text(ctx, buf, -1, SQLITE_TRANSIENT);
}
static void failFunc(sqlite3_context *ctx, int argc, sqlite3_value **argv){
  (void)argc; (void)argv;
  sqlite3_result_error(ctx, "failFunc says no", -1);
}
static void blobFunc(sqlite3_context *ctx, int argc, sqlite3_value **argv){
  static const unsigned char a[] = {1, 2, 3, 0xfe};
  (void)argc; (void)argv;
  sqlite3_result_blob(ctx, a, 4, SQLITE_STATIC);
}

/* An aggregate: the sum of squares; also a window function */
typedef struct SumSq { sqlite3_int64 n; double s; } SumSq;
static void sqStep(sqlite3_context *ctx, int argc, sqlite3_value **argv){
  SumSq *p = (SumSq*)sqlite3_aggregate_context(ctx, sizeof(SumSq));
  double v = sqlite3_value_double(argv[0]);
  (void)argc;
  p->n++;
  p->s += v*v;
}
static void sqInverse(sqlite3_context *ctx, int argc, sqlite3_value **argv){
  SumSq *p = (SumSq*)sqlite3_aggregate_context(ctx, sizeof(SumSq));
  double v = sqlite3_value_double(argv[0]);
  (void)argc;
  p->n--;
  p->s -= v*v;
}
static void sqValue(sqlite3_context *ctx){
  SumSq *p = (SumSq*)sqlite3_aggregate_context(ctx, 0);
  sqlite3_result_double(ctx, p ? p->s : 0.0);
}
static void sqFinal(sqlite3_context *ctx){
  SumSq *p = (SumSq*)sqlite3_aggregate_context(ctx, 0);
  if( p==0 || p->n==0 ){ sqlite3_result_null(ctx); return; }
  sqlite3_result_double(ctx, p->s);
}

static int nDestroyed = 0;
static void destroyArg(void *p){ (void)p; nDestroyed++; }

/* A collation: by length, then reversed bytes */
static int lenCmp(void *pArg, int n1, const void *z1, int n2, const void *z2){
  (void)pArg;
  if( n1!=n2 ) return n1 - n2;
  return -memcmp(z1, z2, n1);
}

/* Hooks */
static int nCommit = 0, nRollback = 0;
static int commitHook(void *p){ (void)p; nCommit++; return 0; }
static int vetoHook(void *p){ (void)p; return 1; }
static void rollbackHook(void *p){ (void)p; nRollback++; }
static void updateHook(void *p, int op, const char *zDb, const char *zTab, sqlite3_int64 r){
  (void)p;
  printf("  update op=%d %s.%s rowid=%lld\n", op, zDb, zTab, r);
}
static int busyCalls = 0;
static int busyHandler(void *p, int n){ (void)p; busyCalls++; return n<2; }

int main(int argc, char **argv){
  sqlite3 *db = 0, *db2 = 0;
  sqlite3_stmt *pStmt = 0;
  int rc, i;
  if( argc<2 ){ fprintf(stderr, "usage: %s DIR\n", argv[0]); return 1; }
  zDir = argv[1];

  printf("version %s %d %d\n", sqlite3_libversion(), sqlite3_libversion_number(),
         strcmp(sqlite3_sourceid(), SQLITE_SOURCE_ID)==0);
  printf("complete %d %d\n", sqlite3_complete("SELECT 1;"), sqlite3_complete("SELECT 1"));
  printf("errstr %s / %s / %s\n", sqlite3_errstr(SQLITE_BUSY), sqlite3_errstr(SQLITE_ROW),
         sqlite3_errstr(SQLITE_IOERR_READ));

  /* Opening */
  rc = sqlite3_open_v2(path("nosuchdir/x.db"), &db, SQLITE_OPEN_READWRITE, 0);
  printf("open missing -> %d %d [%s]\n", rc, sqlite3_errcode(db), sqlite3_errmsg(db));
  printf("close -> %d\n", sqlite3_close(db));
  rc = sqlite3_open(path("a.db"), &db);
  printf("open -> %d autocommit=%d readonly=%d %d\n", rc, sqlite3_get_autocommit(db),
         sqlite3_db_readonly(db, "main"), sqlite3_db_readonly(db, "nosuch"));
  printf("filename ends with a.db: %d\n",
         strstr(sqlite3_db_filename(db, "main"), "a.db")!=0);

  /* exec */
  exec(db, "CREATE TABLE t(a INTEGER PRIMARY KEY, b TEXT, c REAL, d BLOB)");
  exec(db, "INSERT INTO t(b,c,d) VALUES('one', 1.5, x'00ff'), ('two', NULL, NULL)");
  printf("changes %d total %d last rowid %lld\n", sqlite3_changes(db),
         sqlite3_total_changes(db), sqlite3_last_insert_rowid(db));
  exec(db, "SELECT * FROM t ORDER BY a");
  exec(db, "SELECT nosuch FROM t");
  exec(db, "INSERT INTO t(a) VALUES(1)");
  printf("errcode %d extended %d offset %d\n", sqlite3_errcode(db), sqlite3_extended_errcode(db),
         sqlite3_error_offset(db));
  sqlite3_extended_result_codes(db, 1);
  exec(db, "INSERT INTO t(a) VALUES(1)");

  /* Statements */
  query(db, "SELECT a, b, c, d, a+0.5, NULL FROM t ORDER BY a; SELECT 2");
  query(db, "SELECT * FROM nosuch");
  query(db, "SELECT 1 +");
  query(db, "   ");

  rc = sqlite3_prepare_v2(db, "INSERT INTO t(b,c,d) VALUES(?1, :c, @d)", -1, &pStmt, 0);
  printf("prepare insert -> %d params=%d names=%s,%s,%s index(:c)=%d index(@x)=%d\n", rc,
         sqlite3_bind_parameter_count(pStmt), sqlite3_bind_parameter_name(pStmt, 1),
         sqlite3_bind_parameter_name(pStmt, 2), sqlite3_bind_parameter_name(pStmt, 3),
         sqlite3_bind_parameter_index(pStmt, ":c"), sqlite3_bind_parameter_index(pStmt, "@x"));
  printf("readonly=%d busy=%d sql=[%s]\n", sqlite3_stmt_readonly(pStmt), sqlite3_stmt_busy(pStmt),
         sqlite3_sql(pStmt));
  printf("next_stmt is it: %d\n", sqlite3_next_stmt(db, 0)==pStmt);
  for(i=0; i<3; i++){
    char buf[20];
    snprintf(buf, sizeof(buf), "row-%d", i);
    sqlite3_bind_text(pStmt, 1, buf, -1, SQLITE_TRANSIENT);
    if( i==0 ) sqlite3_bind_int(pStmt, 2, 7);
    if( i==1 ) sqlite3_bind_double(pStmt, 2, 2.25);
    if( i==2 ) sqlite3_bind_null(pStmt, 2);
    if( i==0 ) sqlite3_bind_blob(pStmt, 3, "\x01\x02\x03", 3, SQLITE_STATIC);
    if( i==1 ) sqlite3_bind_zeroblob(pStmt, 3, 4);
    if( i==2 ) sqlite3_bind_int64(pStmt, 3, (sqlite3_int64)1<<40);
    if( i==2 ){
      char *z = sqlite3_expanded_sql(pStmt);
      printf("expanded: %s\n", z);
      sqlite3_free(z);
    }
    rc = sqlite3_step(pStmt);
    printf("insert %d -> %d rowid %lld\n", i, rc, sqlite3_last_insert_rowid(db));
    sqlite3_reset(pStmt);
  }
  printf("bind out of range -> %d\n", sqlite3_bind_int(pStmt, 9, 1));
  sqlite3_clear_bindings(pStmt);
  printf("after clear: step -> %d\n", sqlite3_step(pStmt));
  printf("db_handle: %d\n", sqlite3_db_handle(pStmt)==db);
  printf("finalize -> %d\n", sqlite3_finalize(pStmt));
  query(db, "SELECT a, b, typeof(c), c, hex(d) FROM t ORDER BY a");

  /* get_table */
  {
    char **az = 0; int nRow = 0, nCol = 0; char *zErr = 0;
    rc = sqlite3_get_table(db, "SELECT a, b FROM t WHERE a<4 ORDER BY a", &az, &nRow, &nCol, &zErr);
    printf("get_table -> %d %dx%d:", rc, nRow, nCol);
    for(i=0; i<(nRow+1)*nCol; i++) printf(" %s", az[i] ? az[i] : "NULL");
    printf("\n");
    sqlite3_free_table(az);
    rc = sqlite3_get_table(db, "SELECT * FROM nosuch", &az, &nRow, &nCol, &zErr);
    printf("get_table bad -> %d [%s]\n", rc, zErr);
    sqlite3_free(zErr);
  }

  /* Functions */
  rc = sqlite3_create_function(db, "half", 1, SQLITE_UTF8|SQLITE_DETERMINISTIC, 0, halfFunc, 0, 0);
  printf("create half -> %d\n", rc);
  rc = sqlite3_create_function_v2(db, "tag", -1, SQLITE_UTF8, (void*)"T", tagFunc, 0, 0, destroyArg);
  printf("create tag -> %d\n", rc);
  sqlite3_create_function(db, "fail", 0, SQLITE_UTF8, 0, failFunc, 0, 0);
  sqlite3_create_function(db, "blobby", 0, SQLITE_UTF8, 0, blobFunc, 0, 0);
  rc = sqlite3_create_window_function(db, "sumsq", 1, SQLITE_UTF8, 0, sqStep, sqFinal,
                                      sqValue, sqInverse, destroyArg);
  printf("create sumsq -> %d\n", rc);
  rc = sqlite3_create_function(db, "bad", 1, SQLITE_UTF8, 0, halfFunc, sqStep, 0);
  printf("create bad -> %d\n", rc);
  query(db, "SELECT half(5), half(NULL), tag(1, 'x', NULL, 2.5), hex(blobby())");
  query(db, "SELECT fail()");
  query(db, "SELECT sumsq(a), sumsq(c) FROM t");
  query(db, "SELECT a, sumsq(a) OVER (ORDER BY a ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t");
  query(db, "SELECT sumsq(a) FROM t WHERE 0");
  rc = sqlite3_create_function_v2(db, "tag", -1, SQLITE_UTF8, 0, 0, 0, 0, 0);
  printf("delete tag -> %d destroyed=%d\n", rc, nDestroyed);
  query(db, "SELECT tag(1)");

  /* Collations */
  rc = sqlite3_create_collation_v2(db, "bylen", SQLITE_UTF8, 0, lenCmp, destroyArg);
  printf("create collation -> %d\n", rc);
  query(db, "SELECT b FROM t ORDER BY b COLLATE bylen");
  query(db, "SELECT 'abc' = 'ABC' COLLATE nosuch");

  /* Hooks */
  sqlite3_commit_hook(db, commitHook, 0);
  sqlite3_rollback_hook(db, rollbackHook, 0);
  sqlite3_update_hook(db, updateHook, 0);
  exec(db, "UPDATE t SET b='uno' WHERE a=1");
  exec(db, "BEGIN; DELETE FROM t WHERE a=2; ROLLBACK");
  sqlite3_commit_hook(db, vetoHook, 0);
  exec(db, "INSERT INTO t(b) VALUES('vetoed')");
  sqlite3_commit_hook(db, 0, 0);
  sqlite3_update_hook(db, 0, 0);
  printf("commits=%d rollbacks=%d\n", nCommit, nRollback);
  query(db, "SELECT count(*) FROM t");

  /* Busy handling between two connections */
  rc = sqlite3_open(path("a.db"), &db2);
  sqlite3_busy_handler(db2, busyHandler, 0);
  exec(db, "BEGIN EXCLUSIVE");
  exec(db2, "SELECT count(*) FROM t");
  printf("busy calls %d\n", busyCalls);
  sqlite3_busy_timeout(db2, 10);
  exec(db2, "SELECT count(*) FROM t");
  exec(db, "COMMIT");
  exec(db2, "SELECT count(*) FROM t");

  /* Backup */
  {
    sqlite3 *dst = 0;
    sqlite3_backup *b;
    sqlite3_open(":memory:", &dst);
    b = sqlite3_backup_init(dst, "main", db, "main");
    printf("backup init %d\n", b!=0);
    rc = sqlite3_backup_step(b, 1);
    printf("backup step(1) -> %d remaining=%d pagecount=%d\n", rc, sqlite3_backup_remaining(b),
           sqlite3_backup_pagecount(b));
    rc = sqlite3_backup_step(b, -1);
    printf("backup step(-1) -> %d remaining=%d\n", rc, sqlite3_backup_remaining(b));
    printf("backup finish -> %d\n", sqlite3_backup_finish(b));
    query(dst, "SELECT count(*), sum(a) FROM t");
    b = sqlite3_backup_init(dst, "main", dst, "main");
    printf("backup to itself %d [%s]\n", b!=0, sqlite3_errmsg(dst));
    sqlite3_close(dst);
  }

  /* Interrupt */
  sqlite3_interrupt(db);
  printf("interrupted %d\n", sqlite3_is_interrupted(db));
  exec(db, "SELECT count(*) FROM t");
  exec(db, "SELECT count(*) FROM t");

  /* Closing with a statement left */
  sqlite3_prepare_v2(db, "SELECT 1", -1, &pStmt, 0);
  rc = sqlite3_close(db);
  printf("close with stmt -> %d [%s]\n", rc, sqlite3_errmsg(db));
  printf("close_v2 with stmt -> %d\n", sqlite3_close_v2(db));
  printf("step on zombie -> %d\n", sqlite3_step(pStmt));
  printf("finalize last -> %d\n", sqlite3_finalize(pStmt));
  printf("close db2 -> %d\n", sqlite3_close(db2));
  printf("destroyed %d\n", nDestroyed);

  /* Memory */
  {
    char *p = sqlite3_malloc(10);
    p = sqlite3_realloc(p, 100);
    printf("malloc %d %d\n", p!=0, sqlite3_malloc(0)==0);
    sqlite3_free(p);
    sqlite3_free(0);
  }
  printf("done\n");
  return 0;
}
