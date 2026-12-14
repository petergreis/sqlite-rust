/* The C side of the TCL test harness (see tools/tcltest/README.md).
**
** Reads requests from stdin and answers on stdout, each a frame: a line
** with the number of fields, then each field as a line with its length in
** bytes followed by the bytes.  Every frame read and written is also
** appended to the log named by the first argument ('<' for a request,
** '>' for a reply), which tests/tcl_suite.rs replays against the port.
**
** Build: gcc -O1 -I<amal> server.c <amal>/sqlite3.c -lm -o tclsrv
*/
#define _GNU_SOURCE
#include "sqlite3.h"
/* The simulated I/O errors (ioerr_patch.py, -DTCLTEST_IOERR). */
extern int sqlite3_io_error_pending, sqlite3_io_error_hit, sqlite3_io_error_hardhit,
  sqlite3_io_error_persist, sqlite3_io_error_benign, sqlite3_diskfull_pending,
  sqlite3_diskfull;
int tcltest_pager_stats(sqlite3*, int, int*);
int tcltest_uses_stmt_journal(sqlite3_stmt*);
/* FTS3 test hooks (ioerr_patch.py, -DTCLTEST_FTS3). */
extern int sqlite3_fts3_enable_parentheses, test_fts3_node_chunksize,
  test_fts3_node_chunk_threshold;
sqlite3_int64 tcltest_fts3_test_tokenizer(void);
#include <stdio.h>
#include <errno.h>
#include <sys/uio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <stdint.h>
#include <sys/stat.h>
#include <ftw.h>
#include <stdarg.h>
#include <stddef.h>

typedef struct { int n, cap; char **z; int *len; } Frame;
static FILE *logf = 0;

static void fr_free(Frame *f){
  for(int i=0;i<f->n;i++) free(f->z[i]);
  free(f->z); free(f->len); f->z=0; f->len=0; f->n=0; f->cap=0;
}
/* Append field Z (malloc'd, NUL-terminated) of N bytes. */
static void fr_push(Frame *f, char *z, int n){
  if(f->n>=f->cap){
    f->cap = f->cap ? f->cap*2 : 16;
    f->z = realloc(f->z, f->cap*sizeof(char*)); f->len = realloc(f->len, f->cap*sizeof(int));
  }
  f->z[f->n]=z; f->len[f->n]=n; f->n++;
}
static void fr_add(Frame *f, const void *p, int n){
  char *z = malloc(n+1); memcpy(z,p,n); z[n]=0; fr_push(f,z,n);
}
static void fr_str(Frame *f, const char *z){ fr_add(f, z, (int)strlen(z)); }
static void fr_int(Frame *f, long long v){ char b[32]; snprintf(b,sizeof b,"%lld",v); fr_str(f,b); }

static void fr_write(FILE *o, Frame *f){
  fprintf(o,"%d\n",f->n);
  for(int i=0;i<f->n;i++){ fprintf(o,"%d\n",f->len[i]); fwrite(f->z[i],1,f->len[i],o); }
}
static void send(Frame *f){
  fr_write(stdout,f); fflush(stdout);
  if(logf){ fputc('>',logf); fr_write(logf,f); fflush(logf); }
}
static int rdline(long *v){
  char b[64]; if(!fgets(b,sizeof b,stdin)) return 0; *v = atol(b); return 1;
}
static int recv(Frame *f){
  long n; fr_free(f);
  if(!rdline(&n)) return 0;
  for(long i=0;i<n;i++){
    long len; if(!rdline(&len)) return 0;
    char *z = malloc(len+1); if(len && fread(z,1,len,stdin)!=(size_t)len){ free(z); return 0; }
    z[len]=0;
    fr_push(f,z,(int)len);
  }
  if(logf){ fputc('<',logf); fr_write(logf,f); fflush(logf); }
  return 1;
}

/* Values: a tag byte, then the payload. */
static void fr_value(Frame *f, sqlite3_value *v){
  int t = sqlite3_value_type(v);
  char *b; int n;
  switch(t){
    case SQLITE_NULL: fr_str(f,"n"); break;
    case SQLITE_INTEGER: { char x[40]; snprintf(x,sizeof x,"i%lld",sqlite3_value_int64(v)); fr_str(f,x); break; }
    case SQLITE_FLOAT: { double d = sqlite3_value_double(v); char x[9]; x[0]='r'; memcpy(&x[1],&d,8); fr_add(f,x,9); break; }
    case SQLITE_TEXT: n = sqlite3_value_bytes(v); b = malloc(n+1); b[0]='t'; memcpy(&b[1],sqlite3_value_text(v),n); fr_add(f,b,n+1); free(b); break;
    default: n = sqlite3_value_bytes(v); b = malloc(n+1); b[0]='b'; if(n) memcpy(&b[1],sqlite3_value_blob(v),n); fr_add(f,b,n+1); free(b); break;
  }
}
/* A tagged text or blob (tag 't' or 'b'), or 'n' for a null pointer. */
static void fr_tagged(Frame *f, char tag, const void *p, int n){
  if(!p){ fr_str(f,"n"); return; }
  char *b = malloc(n+1); b[0]=tag; if(n) memcpy(&b[1],p,n); fr_add(f,b,n+1); free(b);
}
static void fr_real(Frame *f, double d){ char x[9]; x[0]='r'; memcpy(&x[1],&d,8); fr_add(f,x,9); }
static int execCb(void *p, int n, char **v, char **c){
  Frame *o = (Frame*)p;
  if(o->n==3){ fr_int(o,n); for(int i=0;i<n;i++) fr_tagged(o,'t',c[i],c[i]?(int)strlen(c[i]):0); }
  if(v) for(int i=0;i<n;i++) fr_tagged(o,'t',v[i],v[i]?(int)strlen(v[i]):0);
  return 0;
}
static double getd(const char *z){ double d; memcpy(&d,z,8); return d; }

#define MAXH 1000
static sqlite3 *aDb[MAXH];
static sqlite3_stmt **aStmt = 0;   /* grows as statements are made */
static int nStmt = 1;
static int nStmtAlloc = 0;

static sqlite3 *getdb(Frame *f,int i){ int h = atoi(f->z[i]); return (h>0 && h<MAXH) ? aDb[h] : 0; }
static sqlite3_stmt *getst(Frame *f,int i){ int h = atoi(f->z[i]); return (h>0 && h<nStmt) ? aStmt[h] : 0; }

static int serve(Frame *done);

/* The reply to a prepare: "ok", the statement's handle (0 for none),
** the tail, and the statement's parameter and column names. */
static void prepReply(Frame *o, sqlite3_stmt *p, const char *tail, int nTail){
  int h = 0;
  if(p){
    if( nStmt>=nStmtAlloc ){
      nStmtAlloc = nStmtAlloc ? nStmtAlloc*2 : 1024;
      aStmt = realloc(aStmt, nStmtAlloc*sizeof(aStmt[0]));
    }
    h = nStmt++; aStmt[h] = p;
  }
  fr_str(o,"ok"); fr_int(o,h); fr_add(o, tail, nTail);
  if(p){
    int np = sqlite3_bind_parameter_count(p);
    fr_int(o,np);
    for(int i=1;i<=np;i++){ const char *z = sqlite3_bind_parameter_name(p,i); fr_str(o, z?z:""); }
    int nc = sqlite3_column_count(p);
    for(int i=0;i<nc;i++) fr_str(o, sqlite3_column_name(p,i));
  }
}


/* A TCL function or collation: send the call, then serve requests until
** the reply ("ret" or "reterr") comes. */
static void tclFunc(sqlite3_context *ctx, int argc, sqlite3_value **argv){
  Frame o = {0}, r = {0};
  fr_str(&o,"call"); fr_int(&o,(long long)(intptr_t)sqlite3_user_data(ctx));
  for(int i=0;i<argc;i++) fr_value(&o,argv[i]);
  send(&o); fr_free(&o);
  if(!serve(&r)){ sqlite3_result_error(ctx,"harness: connection lost",-1); return; }
  if(strcmp(r.z[0],"ret")==0 && r.n>1){
    const char *v = r.z[1]; int n = r.len[1]-1;
    switch(v[0]){
      case 'n': sqlite3_result_null(ctx); break;
      case 'i': sqlite3_result_int64(ctx, atoll(v+1)); break;
      case 'r': sqlite3_result_double(ctx, getd(v+1)); break;
      case 't': sqlite3_result_text(ctx, v+1, n, SQLITE_TRANSIENT); break;
      default: sqlite3_result_blob(ctx, v+1, n, SQLITE_TRANSIENT); break;
    }
  }else{
    sqlite3_result_error(ctx, r.n>1 ? r.z[1] : "", r.n>1 ? r.len[1] : 0);
  }
  fr_free(&r);
}
/* UTF-16 to UTF-8 as sqlite3VdbeMemTranslate converts it: 't' and the
** text, in a new buffer of *pn bytes. */
static char *u16to8(const unsigned char *z, int n, int be, int *pn){
  const unsigned char *zEnd = z + (n & ~1);
  char *out = malloc(n*2 + 2), *o = out;
  *o++ = 't';
  while( z<zEnd ){
    unsigned int c = be ? (z[0]<<8) + z[1] : z[0] + (z[1]<<8);
    z += 2;
    if( c>=0xd800 && c<0xe000 && z<zEnd ){
      unsigned int c2 = be ? (z[0]<<8) + z[1] : z[0] + (z[1]<<8);
      z += 2;
      c = (c2&0x03FF) + ((c&0x003F)<<10) + (((c&0x03C0)+0x0040)<<10);
    }
    if( c<0x80 ){ *o++ = (char)c; }
    else if( c<0x800 ){ *o++ = 0xC0+((c>>6)&0x1F); *o++ = 0x80+(c&0x3F); }
    else if( c<0x10000 ){ *o++ = 0xE0+((c>>12)&0x0F); *o++ = 0x80+((c>>6)&0x3F); *o++ = 0x80+(c&0x3F); }
    else{ *o++ = 0xF0+((c>>18)&0x07); *o++ = 0x80+((c>>12)&0x3F); *o++ = 0x80+((c>>6)&0x3F); *o++ = 0x80+(c&0x3F); }
  }
  *pn = (int)(o - out);
  return out;
}

/* A collation calling TCL: p is (ID<<2)|ENC; the texts go as UTF-8. */
static int tclCmp(void *p, int n1, const void *z1, int n2, const void *z2){
  Frame o = {0}, r = {0};
  long long v = (long long)(intptr_t)p; int enc = (int)(v & 3);
  fr_str(&o,"cmp"); fr_int(&o, v>>2);
  if( enc==SQLITE_UTF16LE || enc==SQLITE_UTF16BE ){
    int n; char *b = u16to8(z1, n1, enc==SQLITE_UTF16BE, &n); fr_add(&o,b,n); free(b);
    b = u16to8(z2, n2, enc==SQLITE_UTF16BE, &n); fr_add(&o,b,n); free(b);
  }else{
  char *b = malloc(n1+1); b[0]='t'; memcpy(&b[1],z1,n1); fr_add(&o,b,n1+1); free(b);
  b = malloc(n2+1); b[0]='t'; memcpy(&b[1],z2,n2); fr_add(&o,b,n2+1); free(b);
  }
  send(&o); fr_free(&o);
  int res = 0;
  if(serve(&r) && r.n>1) res = atoi(r.z[1]+1);
  fr_free(&r);
  return res;
}


/* A destructor calling TCL: [::harness_destroy ID] runs the script the
** harness keeps for ID (sqlite3_create_function_v2 and
** sqlite3_create_collation_v2 of test1.c). */
static void harnessDestroy(long long id){
  Frame o = {0}, r = {0};
  if( id==0 ) return;
  fr_str(&o,"tcl"); fr_str(&o,"call"); fr_str(&o,"::harness_destroy"); fr_int(&o,id);
  send(&o); fr_free(&o);
  serve(&r); fr_free(&r);
}
static void cf2Nop(sqlite3_context *c, int n, sqlite3_value **a){ (void)c; (void)n; (void)a; }
static void cf2NopFinal(sqlite3_context *c){ (void)c; }
static void cf2Destroy(void *p){ harnessDestroy((long long)(intptr_t)p); }
typedef struct Coll2 Coll2;
struct Coll2 { long long cmp; long long del; };
static int coll2Cmp(void *p, int n1, const void *z1, int n2, const void *z2){
  Coll2 *c = (Coll2*)p;
  return tclCmp((void*)(intptr_t)((c->cmp<<2)|SQLITE_UTF8), n1, z1, n2, z2);
}
static void coll2Del(void *p){
  Coll2 *c = (Coll2*)p;
  harnessDestroy(c->del);
  free(c);
}

/* sqlite3_create_window_function (test_window.c): the methods call
** [::harness_win ID METHOD HASVAL VAL ARGS...]; the value between calls
** (TestWindowCtx.pVal) is kept here, as text. */
typedef struct WinCtx WinCtx;
struct WinCtx { int bSet; char *z; };
static void winCall(sqlite3_context *ctx, const char *zMethod, int nArg, sqlite3_value **apArg, int bFinal){
  long long id = (long long)(intptr_t)sqlite3_user_data(ctx);
  WinCtx *p = sqlite3_aggregate_context(ctx, sizeof(WinCtx));
  Frame o = {0}, r = {0};
  if( p==0 ) return;
  fr_str(&o,"tcl"); fr_str(&o,"call"); fr_str(&o,"::harness_win"); fr_int(&o,id); fr_str(&o,zMethod);
  fr_int(&o,p->bSet); fr_str(&o, p->z ? p->z : "");
  for(int i=0; i<nArg; i++){
    const char *z = (const char*)sqlite3_value_text(apArg[i]);
    fr_str(&o, z ? z : "");
  }
  send(&o); fr_free(&o);
  if( serve(&r) && r.n>1 ){
    const char *zRes = !strcmp(r.z[0],"ret") ? r.z[1]+1 : r.z[1];
    if( strcmp(r.z[0],"ret") ){
      sqlite3_result_error(ctx, zRes, -1);
    }else if( zMethod[0]=='s' || zMethod[0]=='i' ){   /* step, inverse */
      free(p->z); p->z = strdup(zRes); p->bSet = 1;
    }else{
      sqlite3_result_text(ctx, zRes, -1, SQLITE_TRANSIENT);
    }
  }
  if( bFinal ){ free(p->z); p->z = 0; p->bSet = 0; }
  fr_free(&r);
}
static void winStep(sqlite3_context *c, int n, sqlite3_value **a){ winCall(c, "step", n, a, 0); }
static void winInverse(sqlite3_context *c, int n, sqlite3_value **a){ winCall(c, "inverse", n, a, 0); }
static void winValue(sqlite3_context *c){ winCall(c, "value", 0, 0, 0); }
static void winFinal(sqlite3_context *c){ winCall(c, "final", 0, 0, 1); }

/* test_create_sumint and test_override_sum (test_window.c). */
static void sumintStep(
  sqlite3_context *ctx, 
  int nArg, 
  sqlite3_value *apArg[]
){
  sqlite3_int64 *pInt;

  (void)nArg;
  if( sqlite3_value_type(apArg[0])!=SQLITE_INTEGER ){
    sqlite3_result_error(ctx, "invalid argument", -1);
    return;
  }
  pInt = (sqlite3_int64*)sqlite3_aggregate_context(ctx, sizeof(sqlite3_int64));
  if( pInt ){
    *pInt += sqlite3_value_int64(apArg[0]);
  }
}

/*
** xInverse for sumint().
*/
static void sumintInverse(
  sqlite3_context *ctx, 
  int nArg, 
  sqlite3_value *apArg[]
){
  sqlite3_int64 *pInt;
  pInt = (sqlite3_int64*)sqlite3_aggregate_context(ctx, sizeof(sqlite3_int64));
  *pInt -= sqlite3_value_int64(apArg[0]);
}

/*
** xFinal for sumint().
*/
static void sumintFinal(sqlite3_context *ctx){
  sqlite3_int64 res = 0;
  sqlite3_int64 *pInt;
  pInt = (sqlite3_int64*)sqlite3_aggregate_context(ctx, 0);
  if( pInt ) res = *pInt;
  sqlite3_result_int64(ctx, res);
}

/*
** xValue for sumint().
*/
static void sumintValue(sqlite3_context *ctx){
  sqlite3_int64 res = 0;
  sqlite3_int64 *pInt;
  pInt = (sqlite3_int64*)sqlite3_aggregate_context(ctx, 0);
  if( pInt ) res = *pInt;
  sqlite3_result_int64(ctx, res);
}


/* vfs_unregister_all's saved VFSes. */
static sqlite3_vfs *aSavedVfs[20];
static int nSavedVfs = 0;
char *tcltest_varint_test(unsigned int, unsigned int, unsigned int, unsigned int);

/* test_autovacuum_pages's callback: [::harness_avp SCHEMA N1 N2 N3], an
** integer, or "" for none (then all free pages). */
static unsigned int t1Avp(void *p, const char *zSchema, unsigned int a, unsigned int b, unsigned int c){
  Frame o = {0}, r = {0};
  unsigned int x = b;
  (void)p;
  fr_str(&o,"tcl"); fr_str(&o,"call"); fr_str(&o,"::harness_avp"); fr_str(&o,zSchema);
  fr_int(&o,a); fr_int(&o,b); fr_int(&o,c);
  send(&o); fr_free(&o);
  if( serve(&r) && r.n>1 && r.z[1][1] ) x = (unsigned int)atoll(r.z[1]+1);
  fr_free(&r);
  return x;
}

/* test_sqlite3_log's callback: [::harness_log CODE MSG] in the harness. */
static void t1Log(void *p, int err, const char *zMsg){
  Frame o = {0}, r = {0};
  (void)p;
  /* (Not the reports of sqlite3ReportError, "... at line N of [...]": the
  ** port has no C source lines.) */
  if( zMsg && strstr(zMsg, " at line ") && zMsg[strlen(zMsg)-1]==']' ) return;
  fr_str(&o,"tcl"); fr_str(&o,"call"); fr_str(&o,"::harness_log"); fr_int(&o,err);
  if( zMsg && strncmp(zMsg, "os_unix.c:", 10)==0 && strstr(zMsg, ") ") ){
    /* An OS error, "os_unix.c:LINE: (ERRNO) FUNC(PATH) - TEXT": only
    ** "os_unix: FUNC(PATH)", as the port has no C line numbers and errno
    ** and the text depend on the system. */
    const char *z = strstr(zMsg, ") ") + 2;
    const char *e = strstr(z, ") - ");
    int n = e ? (int)(e - z) + 1 : (int)strlen(z);
    char *b = malloc(n + 10);
    memcpy(b, "os_unix: ", 9); memcpy(b+9, z, n); b[9+n] = 0;
    fr_str(&o, b); free(b);
  }else{
    fr_str(&o, zMsg ? zMsg : "");
  }
  send(&o); fr_free(&o);
  serve(&r);
  fr_free(&r);
}

/* The authorizer: "auth ID CODE A1 A2 A3 A4" (texts, NULL as ""); the
** reply is the code to return. */
static int tclAuth(void *p, int code, const char *a1, const char *a2, const char *a3, const char *a4){
  Frame o = {0}, r = {0};
  const char *a[4] = {a1, a2, a3, a4};
  fr_str(&o,"auth"); fr_int(&o,(long long)(intptr_t)p); fr_int(&o,code);
  for(int i=0;i<4;i++) fr_tagged(&o,'t',a[i]?a[i]:"",a[i]?(int)strlen(a[i]):0);
  send(&o); fr_free(&o);
  int res = 999;
  if(serve(&r) && r.n>1 && !strcmp(r.z[0],"ret")) res = atoi(r.z[1]+1);
  fr_free(&r);
  return res;
}

static int rmEntry(const char *p, const struct stat *s, int t, struct FTW *w){
  (void)s; (void)t; (void)w; remove(p); return 0;
}
#include "tvfs.c"
#include "tclvt.c"
#include "echo.c"
#include "testfunc.c"
#include "md5.c"
#include "backup.c"
#include "hooks.c"
#include "test1func.c"
#include "rtreegeom.c"
#include "rtreedoc.c"
#include "tclvar.c"
#include "schemamod.c"
#include "fsmod.c"
#include "fts5.c"
#include "blob.c"
#include "devsym.c"
#include "superlock.c"
#include "multiplex.c"
#include "quota.c"
#include "crash.c"
#include "intarray.c"

/* load_static_extension: the extensions of ext/misc compiled in (see
** build.sh), the ones the port has too (crates/tcltest/src/ext). */
extern int sqlite3_csv_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_decimal_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_eval_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_ieee_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_prefixes_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_qpvtab_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_randomjson_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_regexp_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_remember_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_series_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_stmtrand_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_strdup_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_unionvtab_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_totype_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_explain_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_closure_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_fuzzer_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_spellfix_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_nextchar_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_wholenumber_init(sqlite3*,char**,const sqlite3_api_routines*);
extern int sqlite3_fileio_init(sqlite3*,char**,const sqlite3_api_routines*);
static const struct {
  const char *zName;
  int (*xInit)(sqlite3*,char**,const sqlite3_api_routines*);
} aStaticExt[] = {
  { "csv", sqlite3_csv_init },
  { "decimal", sqlite3_decimal_init },
  { "eval", sqlite3_eval_init },
  { "ieee754", sqlite3_ieee_init },
  { "prefixes", sqlite3_prefixes_init },
  { "qpvtab", sqlite3_qpvtab_init },
  { "randomjson", sqlite3_randomjson_init },
  { "regexp", sqlite3_regexp_init },
  { "remember", sqlite3_remember_init },
  { "series", sqlite3_series_init },
  { "stmtrand", sqlite3_stmtrand_init },
  { "strdup", sqlite3_strdup_init },
  { "unionvtab", sqlite3_unionvtab_init },
  { "totype", sqlite3_totype_init },
  { "explain", sqlite3_explain_init },
  { "closure", sqlite3_closure_init },
  { "fuzzer", sqlite3_fuzzer_init },
  { "spellfix", sqlite3_spellfix_init },
  { "nextchar", sqlite3_nextchar_init },
  { "wholenumber", sqlite3_wholenumber_init },
  { "fileio", sqlite3_fileio_init },
};
/* "loadext DB NAME": "ok RC MSG" (MSG "n" for none), or "err" if there
** is no such extension. */
static void loadExtRequest(Frame *f, Frame *o){
  sqlite3 *db = getdb(f, 1);
  for(unsigned i=0; i<sizeof(aStaticExt)/sizeof(aStaticExt[0]); i++){
    if( strcmp(f->z[2], aStaticExt[i].zName)==0 ){
      char *zErr = 0;
      int rc = aStaticExt[i].xInit(db, &zErr, 0);
      fr_str(o, "ok"); fr_int(o, rc);
      fr_tagged(o, 't', zErr, zErr ? (int)strlen(zErr) : 0);
      sqlite3_free(zErr);
      return;
    }
  }
  fr_str(o, "err"); fr_int(o, 1); fr_str(o, "no such extension");
}

static void reply_rc(int rc){ Frame o={0}; fr_str(&o,"ok"); fr_int(&o,rc); send(&o); fr_free(&o); }

/* tStep of test_func.c */
static void abuseStep(sqlite3_context *a, int b, sqlite3_value **c){ (void)a; (void)b; (void)c; }

/* Handle one request; returns 0 at a "ret"/"reterr" (left in *f). */
static int handle(Frame *f){
  const char *c = f->z[0];
  Frame o = {0};
  if(!strcmp(c,"ret") || !strcmp(c,"reterr")) return 0;
  if( crashStop && strcmp(c,"crashchild") ){
    /* (A crashed child: see crash.c.) */
    fr_str(&o,"dead");
    send(&o); fr_free(&o);
    return 1;
  }
  if(!strcmp(c,"open")){              /* open FILE FLAGS VFS */
    sqlite3 *db = 0; int h;
    for(h=1; h<MAXH && aDb[h]; h++);
    int rc;
    if( f->n>5 && atoi(f->z[5])==1 ){     /* open16: FILE is UTF-16 */
      char *z = malloc(f->len[1] + 4);
      memcpy(z, f->z[1], f->len[1]); memset(z + f->len[1], 0, 4);
      rc = sqlite3_open16(z, &db);
      free(z);
    }else{
      rc = sqlite3_open_v2(f->z[1], &db, atoi(f->z[2]), f->len[3] ? f->z[3] : 0);
    }
    if(rc){
      fr_str(&o,"err"); fr_int(&o,rc); fr_str(&o, db ? sqlite3_errmsg(db) : "out of memory");
      if( db && f->n>4 && atoi(f->z[4])==1 ){
        aDb[h] = db; fr_int(&o,h);      /* kept: sqlite3_open gives it anyway */
      }else{
        sqlite3_close(db);
      }
    }else{
      aDb[h] = db; fr_str(&o,"ok"); fr_int(&o,h);
    }
  }else if(!strcmp(c,"close")){
    int h = atoi(f->z[1]);
    int rc = f->n>2 && atoi(f->z[2])==2 ? sqlite3_close_v2(aDb[h]) : sqlite3_close(aDb[h]);
    if(rc==SQLITE_OK) aDb[h]=0;
    fr_str(&o,"ok"); fr_int(&o,rc);
  }else if(!strcmp(c,"prepare")){     /* prepare DB SQL */
    sqlite3 *db = getdb(f,1); sqlite3_stmt *p = 0; const char *tail = 0;
    int ver = f->n>3 ? atoi(f->z[3]) : 2;   /* prepare DB SQL ?VERSION ?FLAGS?? */
    int rc = ver==1 ? sqlite3_prepare(db, f->z[2], f->len[2], &p, &tail)
           : ver==3 ? sqlite3_prepare_v3(db, f->z[2], f->len[2], f->n>4 ? atoi(f->z[4]) : 0, &p, &tail)
           : sqlite3_prepare_v2(db, f->z[2], f->len[2], &p, &tail);
    if(rc){
      fr_str(&o,"err"); fr_int(&o,rc); fr_str(&o,sqlite3_errmsg(db));
    }else{
      prepReply(&o, p, tail, (int)(f->len[2] - (tail - f->z[2])));
    }
  }else if(!strcmp(c,"prepare16")){   /* prepare16 DB SQL BYTES VERSION */
    /* test1.c's test_prepare16: the tail is the rest of the argument,
    ** from the tail pointer to its end. */
    sqlite3 *db = getdb(f,1); sqlite3_stmt *p = 0; const void *tail = 0;
    int nByte = atoi(f->z[3]); int ver = atoi(f->z[4]);
    char *z = malloc(f->len[2] + 4);
    memcpy(z, f->z[2], f->len[2]); memset(z + f->len[2], 0, 4);
    int rc = ver==1 ? sqlite3_prepare16(db, z, nByte, &p, &tail)
           : sqlite3_prepare16_v2(db, z, nByte, &p, &tail);
    if(rc){
      fr_str(&o,"err"); fr_int(&o,rc); fr_str(&o,sqlite3_errmsg(db));
    }else{
      int off = tail ? (int)((const char*)tail - z) : f->len[2];
      prepReply(&o, p, f->z[2] + off, f->len[2] - off);
    }
    free(z);
  }else if(!strcmp(c,"bind")){        /* bind STMT I VALUE */
    sqlite3_stmt *p = getst(f,1); int i = atoi(f->z[2]); const char *v = f->z[3]; int n = f->len[3]-1;
    int rc;
    switch(v[0]){
      case 'n': rc = sqlite3_bind_null(p,i); break;
      case 'i': rc = sqlite3_bind_int64(p,i,atoll(v+1)); break;
      case 'r': rc = sqlite3_bind_double(p,i,getd(v+1)); break;
      case 't': rc = sqlite3_bind_text(p,i,v+1,n,SQLITE_TRANSIENT); break;
      case 'z': rc = sqlite3_bind_zeroblob(p,i,atoi(v+1)); break;
      case 'Z': rc = sqlite3_bind_zeroblob64(p,i,atoll(v+1)); break;
      case 'u': rc = sqlite3_bind_text16(p,i,v+1,n,SQLITE_TRANSIENT); break;
      default: rc = sqlite3_bind_blob(p,i,v+1,n,SQLITE_TRANSIENT); break;
    }
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"step")){        /* step STMT: the code, and the row */
    sqlite3_stmt *p = getst(f,1);
    int rc = sqlite3_step(p);
    if(rc==SQLITE_ROW){
      fr_str(&o,"row");
      int nc = sqlite3_data_count(p);
      for(int i=0;i<nc;i++) fr_value(&o, sqlite3_column_value(p,i));
    }else{
      fr_str(&o,"ok"); fr_int(&o,rc);
    }
  }else if(!strcmp(c,"reset")){
    reply_rc(sqlite3_reset(getst(f,1))); return 1;
  }else if(!strcmp(c,"finalize")){
    int h = atoi(f->z[1]); sqlite3_stmt *pF = getst(f,1); int rc = sqlite3_finalize(pF); if( pF ) aStmt[h]=0;
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"clear_bindings")){
    reply_rc(sqlite3_clear_bindings(getst(f,1))); return 1;
  }else if(!strcmp(c,"col")){         /* col STMT I KIND: sqlite3_column_KIND */
    sqlite3_stmt *p = getst(f,1); int i = atoi(f->z[2]); const char *k = f->z[3];
    fr_str(&o,"ok");
    if(!strcmp(k,"type")) fr_int(&o, sqlite3_column_type(p,i));
    else if(!strcmp(k,"int")) fr_int(&o, sqlite3_column_int(p,i));
    else if(!strcmp(k,"int64")) fr_int(&o, sqlite3_column_int64(p,i));
    else if(!strcmp(k,"double")) fr_real(&o, sqlite3_column_double(p,i));
    else if(!strcmp(k,"bytes")) fr_int(&o, sqlite3_column_bytes(p,i));
    else if(!strcmp(k,"bytes16")) fr_int(&o, sqlite3_column_bytes16(p,i));
    else if(!strcmp(k,"text")){ const unsigned char *z = sqlite3_column_text(p,i);
      fr_tagged(&o,'t',z,sqlite3_column_bytes(p,i)); }
    else if(!strcmp(k,"blob")){ int n = sqlite3_column_bytes(p,i); const void *z = sqlite3_column_blob(p,i);
      fr_tagged(&o,'b',z?z:"",n); }
    else if(!strcmp(k,"name")){ const char *z = sqlite3_column_name(p,i); fr_tagged(&o,'t',z,z?(int)strlen(z):0); }
    else if(!strcmp(k,"decltype")){ const char *z = sqlite3_column_decltype(p,i); fr_tagged(&o,'t',z,z?(int)strlen(z):0); }
    else if(!strcmp(k,"text16") || !strcmp(k,"name16") || !strcmp(k,"decltype16")){
      /* test1.c's test_stmt_utf16: up to the first U+0000, and it */
      const char *z = k[0]=='t' ? sqlite3_column_text16(p,i)
                    : k[0]=='n' ? sqlite3_column_name16(p,i) : sqlite3_column_decltype16(p,i);
      if( z ){ int n; for(n=0; z[n] || z[n+1]; n+=2){} fr_tagged(&o,'b',z,n+2); }
      else fr_str(&o,"n");
    }
    else if(!strcmp(k,"expired")) fr_int(&o, sqlite3_expired(p));
    else if(!strcmp(k,"readonly")) fr_int(&o, sqlite3_stmt_readonly(p));
    else if(!strcmp(k,"busy")) fr_int(&o, sqlite3_stmt_busy(p));
    else if(!strcmp(k,"isexplain")) fr_int(&o, sqlite3_stmt_isexplain(p));
    else if(!strcmp(k,"count")) fr_int(&o, sqlite3_column_count(p));
    else if(!strcmp(k,"data_count")) fr_int(&o, sqlite3_data_count(p));
    else fr_str(&o,"n");
  }else if(!strcmp(c,"bparam")){      /* bparam STMT count|name I|index NAME */
    sqlite3_stmt *p = getst(f,1); const char *k = f->z[2];
    fr_str(&o,"ok");
    if(!strcmp(k,"count")) fr_int(&o, sqlite3_bind_parameter_count(p));
    else if(!strcmp(k,"name")){ const char *z = sqlite3_bind_parameter_name(p, atoi(f->z[3]));
      fr_tagged(&o,'t',z,z?(int)strlen(z):0); }
    else fr_int(&o, sqlite3_bind_parameter_index(p, f->z[3]));
  }else if(!strcmp(c,"exec")){        /* exec DB SQL: rc err ncol names... values... */
    sqlite3 *db = getdb(f,1); char *e = 0;
    fr_str(&o,"ok"); fr_int(&o,0); fr_str(&o,"n");
    int rc = sqlite3_exec(db, f->z[2], execCb, &o, &e);
    free(o.z[1]); { char b[32]; snprintf(b,sizeof b,"%d",rc); o.z[1]=strdup(b); o.len[1]=(int)strlen(b); }
    if(e){ free(o.z[2]); o.z[2]=malloc(strlen(e)+2); o.z[2][0]='t'; strcpy(o.z[2]+1,e); o.len[2]=(int)strlen(e)+1; sqlite3_free(e); }
  }else if(!strcmp(c,"dbapi")){       /* dbapi DB KIND ?ARG?: small per-connection calls */
    sqlite3 *db = getdb(f,1); const char *k = f->z[2]; const char *a = f->n>3 && f->len[3] ? f->z[3] : 0;
    fr_str(&o,"ok");
    if(!strcmp(k,"txn_state")) fr_int(&o, sqlite3_txn_state(db,a));
    else if(!strcmp(k,"filename")){ const char *z = sqlite3_db_filename(db,a?a:"main"); fr_tagged(&o,'t',z,z?(int)strlen(z):0); }
    else if(!strcmp(k,"readonly")) fr_int(&o, sqlite3_db_readonly(db,a?a:"main"));
    else if(!strcmp(k,"cacheflush")) fr_int(&o, sqlite3_db_cacheflush(db));
    else if(!strcmp(k,"error_offset")) fr_int(&o, sqlite3_error_offset(db));
    else if(!strcmp(k,"system_errno")) fr_int(&o, sqlite3_system_errno(db));
    else if(!strcmp(k,"ndb")){ extern int tcltest_ndb(sqlite3*); fr_int(&o, tcltest_ndb(db)); }
    else if(!strcmp(k,"interrupt")){ sqlite3_interrupt(db); fr_int(&o, 0); }
    else if(!strcmp(k,"is_interrupted")) fr_int(&o, sqlite3_is_interrupted(db));
    else if(!strcmp(k,"wal_autocheckpoint")) fr_int(&o, sqlite3_wal_autocheckpoint(db, a ? atoi(a) : 0));
    else if(!strcmp(k,"errmsg16")){         /* test1.c: up to the first U+0000 */
      const char *z = sqlite3_errmsg16(db); int n = 0;
      if( z ) for(n=0; z[n] || z[n+1]; n+=2){}
      fr_add(&o, z ? z : "", n);
    }
    else fr_int(&o, -1);
  }else if(!strcmp(c,"t1reg")){       /* t1reg DB NAME: sqlite_register_test_function */
    reply_rc(sqlite3_create_function(getdb(f,1), f->z[2], -1, SQLITE_UTF8, 0, t1TestFunc, 0, 0)); return 1;
  }else if(!strcmp(c,"t1agg")){       /* t1agg DB: sqlite3_create_aggregate */
    sqlite3 *db = getdb(f,1);
    int rc = sqlite3_create_function(db, "x_count", 0, SQLITE_UTF8, 0, 0, t1CountStep, t1CountFinalize);
    if( rc==SQLITE_OK ) rc = sqlite3_create_function(db, "x_count", 1, SQLITE_UTF8, 0, 0, t1CountStep, t1CountFinalize);
    if( rc==SQLITE_OK ) rc = sqlite3_create_function(db, "legacy_count", 0, SQLITE_ANY, 0, 0, legacyCountStep, legacyCountFinalize);
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"collneeded16")){ /* collneeded16 DB ID8 ID16LE ID16BE */
    for(int i=0;i<3;i++) aNeededId[i] = atoll(f->z[2+i]);
    int rc = sqlite3_collation_needed16(getdb(f,1), 0, t1CollNeeded);
    zNeededCollation[0] = 0;
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"lastneeded")){
    fr_str(&o,"ok"); fr_str(&o, zNeededCollation);
  }else if(!strcmp(c,"mprintf")){     /* mprintf N FMT ARG...: N<0 for sqlite3_mprintf */
    /* The arguments are typed: iN (int), IN (64-bit), rDOUBLE (8 bytes),
    ** sTEXT, or n (a NULL string). */
    int n = atoi(f->z[1]); const char *fmt = f->z[2];
    char sig[8] = {0}; int na = f->n - 3;
    long long ai[4] = {0}; double ar[4] = {0}; const char *as[4] = {0};
    for(int i=0; i<na && i<4; i++){
      const char *v = f->z[3+i];
      sig[i] = v[0];
      if( v[0]=='i' || v[0]=='I' ) ai[i] = atoll(v+1);
      else if( v[0]=='r' ) memcpy(&ar[i], v+1, 8);
      else if( v[0]=='s' ) as[i] = v+1;
      else { sig[i] = 's'; as[i] = 0; }
    }
    char *z = 0; char *buf = 0;
    if( n>=0 ){ buf = malloc(n+1); buf[0] = 0; z = buf; }
#define T1PF(...) (n<0 ? (z = sqlite3_mprintf(fmt, __VA_ARGS__)) : sqlite3_snprintf(n, buf, fmt, __VA_ARGS__))
    if( !strcmp(sig,"iii") ) T1PF((int)ai[0], (int)ai[1], (int)ai[2]);
    else if( !strcmp(sig,"III") ) T1PF(ai[0], ai[1], ai[2]);
    else if( !strcmp(sig,"iis") ) T1PF((int)ai[0], (int)ai[1], as[2]);
    else if( !strcmp(sig,"s") ) T1PF(as[0]);
    else if( !strcmp(sig,"sss") ) T1PF(as[0], as[1], as[2]);
    else if( !strcmp(sig,"iir") ) T1PF((int)ai[0], (int)ai[1], ar[2]);
    else if( !strcmp(sig,"r") ) T1PF(ar[0]);
    else if( !strcmp(sig,"i") ) T1PF((int)ai[0]);
#undef T1PF
    fr_str(&o,"ok"); fr_str(&o, z ? z : "");
    if( n<0 ) sqlite3_free(z); else free(buf);
  }else if(!strcmp(c,"snprintf_int")){ /* test_snprintf_int N FMT A */
    char zStr[100]; int n = atoi(f->z[1]);
    if( n>(int)sizeof(zStr) ) n = sizeof(zStr);
    sqlite3_snprintf(sizeof(zStr), zStr, "abcdefghijklmnopqrstuvwxyz");
    sqlite3_snprintf(n, zStr, f->z[2], atoi(f->z[3]));
    fr_str(&o,"ok"); fr_str(&o, zStr);
  }else if(!strcmp(c,"fsmod")){       /* fsmod DB: register_fs_module */
    sqlite3 *db = getdb(f,1);
    sqlite3_create_module(db, "fs", &fsModule, 0);
    sqlite3_create_module(db, "fsdir", &fsdirModule, 0);
    sqlite3_create_module(db, "fstree", &fstreeModule, 0);
    reply_rc(0); return 1;
  }else if(!strcmp(c,"schemamod")){   /* schemamod DB: register_schema_module */
    reply_rc(sqlite3_create_module(getdb(f,1), "schema", &schemaModule, 0)); return 1;
  }else if(!strcmp(c,"tclvarmod")){   /* tclvarmod DB: register_tclvar_module */
    reply_rc(sqlite3_create_module(getdb(f,1), "tclvar", &tclvarModule, 0)); return 1;
  }else if(!strcmp(c,"boxgeom")){     /* boxgeom DB ID: register_box_geom */
    reply_rc(sqlite3_rtree_geometry_callback(getdb(f,1), "box", rtdocBoxGeom,
             (void*)(intptr_t)atoll(f->z[2]))); return 1;
  }else if(!strcmp(c,"boxquery")){    /* boxquery DB ID: register_box_query */
    reply_rc(sqlite3_rtree_query_callback(getdb(f,1), "qbox", rtdocBoxQuery,
             (void*)(intptr_t)atoll(f->z[2]), 0)); return 1;
  }else if(!strcmp(c,"rtreegeom")){   /* rtreegeom DB cube|circle */
    reply_rc(rtreeGeomRegister(getdb(f,1), f->z[2])); return 1;
  }else if(!strcmp(c,"winfunc")){     /* winfunc DB NAME ID */
    reply_rc(sqlite3_create_window_function(getdb(f,1), f->z[2], -1, SQLITE_UTF8,
        (void*)(intptr_t)atoll(f->z[3]), winStep, winFinal, winValue, winInverse, 0)); return 1;
  }else if(!strcmp(c,"sumint")){      /* sumint DB 0|1: test_create_sumint, test_override_sum */
    sqlite3 *db = getdb(f,1);
    reply_rc(atoi(f->z[2]) ? sqlite3_create_function(db, "sum", -1, SQLITE_UTF8, 0, 0, sumintStep, sumintFinal)
                           : sqlite3_create_window_function(db, "sumint", 1, SQLITE_UTF8, 0,
                                 sumintStep, sumintFinal, sumintValue, sumintInverse, 0));
    return 1;
  }else if(!strcmp(c,"aligncoll")){   /* aligncoll DB: add_alignment_test_collations */
    sqlite3 *db = getdb(f,1);
    sqlite3_create_collation(db, "utf16_unaligned", SQLITE_UTF16, 0, alignmentCollFunc);
    sqlite3_create_collation(db, "utf16_aligned", SQLITE_UTF16_ALIGNED, 0, alignmentCollFunc);
    reply_rc(0); return 1;
  }else if(!strcmp(c,"quotaglob")){   /* quotaglob PATTERN TEXT */
    fr_str(&o,"ok"); fr_int(&o, quotaStrglob(f->z[1], f->z[2]));
  }else if(!strcmp(c,"normalize")){   /* normalize SQL: sqlite3_normalize (ext/misc/normalize.c) */
    extern char *sqlite3_normalize(const char*);
    char *z = sqlite3_normalize(f->z[1]);
    fr_str(&o,"ok"); if( z ) fr_tagged(&o,'t',z,(int)strlen(z)); else fr_str(&o,"n");
    sqlite3_free(z);
  }else if(!strcmp(c,"bitvec")){      /* bitvec SIZE OP...: SQLITE_TESTCTRL_BITVEC_TEST */
    int aProg[100]; int n = 0;
    for(int i=2; i<f->n && n<99; i++) aProg[n++] = atoi(f->z[i]);
    aProg[n] = 0;
    fr_str(&o,"ok"); fr_int(&o, sqlite3_test_control(SQLITE_TESTCTRL_BITVEC_TEST, atoi(f->z[1]), aProg));
  }else if(!strcmp(c,"varint")){      /* varint START MULT COUNT INCR: btree_varint_test */
    unsigned int start = (unsigned)atoll(f->z[1]), mult = (unsigned)atoll(f->z[2]);
    unsigned int count = (unsigned)atoll(f->z[3]), incr = (unsigned)atoll(f->z[4]);
    char *zErr = tcltest_varint_test(start, mult, count, incr);
    fr_str(&o,"ok"); fr_str(&o, zErr ? zErr : ""); sqlite3_free(zErr);
  }else if(!strcmp(c,"tkt3134")){     /* tkt3134 DB: test_prepare_tkt3134 */
    static const char zSql[] = "\000SELECT 1";
    sqlite3 *db = getdb(f,1); sqlite3_stmt *p = 0;
    int rc = sqlite3_prepare_v2(db, &zSql[1], 0, &p, 0);
    fr_str(&o,"ok"); fr_int(&o,rc); fr_str(&o, rc ? sqlite3_errmsg(db) : ""); fr_int(&o, p!=0);
    sqlite3_finalize(p);
  }else if(!strcmp(c,"vfsunreg")){    /* vfsunreg: vfs_unregister_all */
    for(nSavedVfs=0; nSavedVfs<20; nSavedVfs++){
      aSavedVfs[nSavedVfs] = sqlite3_vfs_find(0);
      if( aSavedVfs[nSavedVfs]==0 ) break;
      sqlite3_vfs_unregister(aSavedVfs[nSavedVfs]);
    }
    reply_rc(0); return 1;
  }else if(!strcmp(c,"vfsrereg")){    /* vfsrereg: vfs_reregister_all */
    for(int i=nSavedVfs-1; i>=0; i--) sqlite3_vfs_register(aSavedVfs[i], 1);
    reply_rc(0); return 1;
  }else if(!strcmp(c,"avp")){         /* avp DB ON: sqlite3_autovacuum_pages */
    sqlite3 *db = getdb(f,1);
    reply_rc(atoi(f->z[2]) ? sqlite3_autovacuum_pages(db, t1Avp, 0, 0) : sqlite3_autovacuum_pages(db, 0, 0, 0)); return 1;
  }else if(!strcmp(c,"colmeta")){     /* colmeta DB ZDB TBL ?COL?: sqlite3_table_column_metadata */
    sqlite3 *db = getdb(f,1);
    const char *zType = 0, *zColl = 0; int nn = 0, pk = 0, ai = 0;
    int rc = sqlite3_table_column_metadata(db, f->len[2] ? f->z[2] : 0, f->z[3], f->n>4 ? f->z[4] : 0,
                                           &zType, &zColl, &nn, &pk, &ai);
    fr_str(&o,"ok"); fr_int(&o,rc);
    if( rc ){ fr_str(&o, sqlite3_errmsg(db)); }
    else{ fr_str(&o, zType ? zType : ""); fr_str(&o, zColl ? zColl : ""); fr_int(&o,nn); fr_int(&o,pk); fr_int(&o,ai); }
  }else if(!strcmp(c,"bindsel")){     /* bindsel STMT IDX SQL: test_bind_value_from_select */
    sqlite3_stmt *p = getst(f,1), *p2 = 0;
    sqlite3 *db = sqlite3_db_handle(p);
    int rc = sqlite3_prepare_v2(db, f->z[3], -1, &p2, 0);
    fr_str(&o,"ok");
    if( rc ){ fr_int(&o,1); fr_str(&o,"error in SQL: "); fr_str(&o, sqlite3_errmsg(db)); }
    else{
      if( sqlite3_step(p2)==SQLITE_ROW ) sqlite3_bind_value(p, atoi(f->z[2]), sqlite3_column_value(p2, 0));
      rc = sqlite3_finalize(p2);
      if( rc ){ fr_int(&o,1); fr_str(&o,"error runnning SQL: "); fr_str(&o, sqlite3_errmsg(db)); }
      else fr_int(&o,0);
    }
  }else if(!strcmp(c,"log")){         /* log ON: test_sqlite3_log's callback, or none */
    sqlite3_config(SQLITE_CONFIG_LOG, (void*)0, (void*)0);
    if( atoi(f->z[1]) ) sqlite3_config(SQLITE_CONFIG_LOG, t1Log, (void*)0);
    reply_rc(0); return 1;
  }else if(!strcmp(c,"gettable")){    /* gettable DB SQL: rc, then nRow nCol values, or the error */
    char **az = 0; int nRow = 0, nCol = 0; char *e = 0;
    int rc = sqlite3_get_table(getdb(f,1), f->z[2], &az, &nRow, &nCol, &e);
    fr_str(&o,"ok"); fr_int(&o,rc);
    if( rc==SQLITE_OK ){
      fr_int(&o,nRow); fr_int(&o,nCol);
      for(int i=0; i<(nRow+1)*nCol; i++){
        if( az[i] ) fr_tagged(&o,'t',az[i],(int)strlen(az[i])); else fr_str(&o,"n");
      }
    }else{
      fr_str(&o, e ? e : "");
    }
    sqlite3_free_table(az); sqlite3_free(e);
  }else if(!strcmp(c,"seterrmsg")){   /* seterrmsg DB CODE ?MSG? */
    sqlite3 *db = f->len[1] ? getdb(f,1) : 0;
    reply_rc(sqlite3_set_errmsg(db, atoi(f->z[2]), f->n>3 ? f->z[3] : 0)); return 1;
  }else if(!strcmp(c,"errstr")){      /* errstr CODE: sqlite3ErrStr */
    fr_str(&o,"ok"); fr_str(&o, sqlite3_errstr(atoi(f->z[1])));
  }else if(!strcmp(c,"authorizer")){  /* authorizer DB ID (0: none) */
    long long id = atoll(f->z[2]);
    reply_rc(sqlite3_set_authorizer(getdb(f,1), id ? tclAuth : 0, (void*)(intptr_t)id)); return 1;
  }else if(!strcmp(c,"testctrl")){    /* testctrl OP DB ARGS...: sqlite3_test_control */
    int op = atoi(f->z[1]); sqlite3 *db = getdb(f,2); int rc = 0;
    if( op==SQLITE_TESTCTRL_INTERNAL_FUNCTIONS ){
      rc = sqlite3_test_control(op, db);
    }else if( op==SQLITE_TESTCTRL_IMPOSTER ){
      rc = sqlite3_test_control(op, db, f->z[3], atoi(f->z[4]), atoi(f->z[5]));
    }else if( op==SQLITE_TESTCTRL_SORTER_MMAP ){
      rc = sqlite3_test_control(op, db, atoi(f->z[3]));
    }else if( op==SQLITE_TESTCTRL_OPTIMIZATIONS ){
      rc = sqlite3_test_control(op, db, (unsigned int)strtoul(f->z[3], 0, 10));
    }
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"coltypes")){    /* declared types of the columns */
    sqlite3_stmt *p = getst(f,1); fr_str(&o,"ok");
    for(int i=0;i<sqlite3_column_count(p);i++){ const char *z = sqlite3_column_decltype(p,i); fr_str(&o, z?z:""); }
  }else if(!strcmp(c,"sql")){
    sqlite3_stmt *p = getst(f,1); fr_str(&o,"ok");
    const char *z = sqlite3_sql(p); fr_str(&o, z?z:"");
    char *e = sqlite3_expanded_sql(p); fr_str(&o, e?e:""); sqlite3_free(e);
  }else if(!strcmp(c,"fcntl")){       /* fcntl DB DBNAME OP ARG: sqlite3_file_control */
    sqlite3 *db = getdb(f,1); const char *zDb = f->len[2] ? f->z[2] : 0;
    int op = atoi(f->z[3]); int rc;
    if( op==SQLITE_FCNTL_VFSNAME || op==SQLITE_FCNTL_TEMPFILENAME ){
      char *z = 0;
      rc = sqlite3_file_control(db, zDb, op, (void*)&z);
      fr_str(&o,"ok"); fr_int(&o,rc); fr_str(&o, z ? z : ""); sqlite3_free(z);
    }else if( op==SQLITE_FCNTL_SIZE_HINT ){
      sqlite3_int64 x = atoll(f->z[4]);
      rc = sqlite3_file_control(db, zDb, op, (void*)&x);
      fr_str(&o,"ok"); fr_int(&o,rc); fr_int(&o,x);
    }else if( op==SQLITE_FCNTL_DATA_VERSION ){
      unsigned int x = 0;
      rc = sqlite3_file_control(db, zDb, op, (void*)&x);
      fr_str(&o,"ok"); fr_int(&o,rc); fr_int(&o,x);
    }else{
      int x = atoi(f->z[4]);
      rc = sqlite3_file_control(db, zDb, op, (void*)&x);
      fr_str(&o,"ok"); fr_int(&o,rc); fr_int(&o,x);
    }
  }else if(!strcmp(c,"mmapwarm")){    /* mmapwarm DB ?DBNAME?: sqlite3_mmap_warm */
    extern int sqlite3_mmap_warm(sqlite3*, const char*);
    reply_rc(sqlite3_mmap_warm(getdb(f,1), f->n>2 ? f->z[2] : 0)); return 1;
  }else if(!strcmp(c,"abusecf")){     /* abusecf DB: abuse_create_function (test_func.c) */
    /* (The calls with impossible sets of callbacks are left out: the
    ** port's functions cannot be given them.)  0 if all went as expected. */
    sqlite3 *db = getdb(f,1); int rc, bad = 0, mxArg;
    static const char zLong[] = "funcxx"
       "_123456789_123456789_123456789_123456789_123456789"
       "_123456789_123456789_123456789_123456789_123456789"
       "_123456789_123456789_123456789_123456789_123456789"
       "_123456789_123456789_123456789_123456789_123456789"
       "_123456789_123456789_123456789_123456789_123456789";
    static const char zMax[] = "nullx"
       "_123456789_123456789_123456789_123456789_123456789"
       "_123456789_123456789_123456789_123456789_123456789"
       "_123456789_123456789_123456789_123456789_123456789"
       "_123456789_123456789_123456789_123456789_123456789"
       "_123456789_123456789_123456789_123456789_123456789";
    rc = sqlite3_create_function(db, "tx", -2, SQLITE_UTF8, 0, abuseStep, 0, 0);
    if( rc!=SQLITE_MISUSE ) bad = 1;
    rc = sqlite3_create_function(db, "tx", 32768, SQLITE_UTF8, 0, abuseStep, 0, 0);
    if( rc!=SQLITE_MISUSE ) bad = 1;
    rc = sqlite3_create_function(db, zLong, 1, SQLITE_UTF8, 0, abuseStep, 0, 0);
    if( rc!=SQLITE_MISUSE ) bad = 1;
    sqlite3_limit(db, SQLITE_LIMIT_FUNCTION_ARG, 1000000);
    mxArg = sqlite3_limit(db, SQLITE_LIMIT_FUNCTION_ARG, -1);
    rc = sqlite3_create_function(db, zMax, mxArg, SQLITE_UTF8, 0, abuseStep, 0, 0);
    if( rc!=SQLITE_OK ) bad = 1;
    reply_rc(bad); return 1;
  }else if(!strcmp(c,"collbad")){     /* collbad: c_collation_test (test9.c) */
    sqlite3 *db = 0; int rc = sqlite3_open(":memory:", &db);
    if( rc==SQLITE_OK ) rc = sqlite3_create_collation(db, "collate", 456, 0, 0);
    sqlite3_close(db);
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"translate")){   /* translate FROMENC TOENC BYTES: test_translate */
    /* (Over the public API: the text bound to "SELECT ?" of a private
    ** database, read back in TOENC.  The binding takes it to UTF-8.) */
    static sqlite3 *tdb = 0;
    int ef = atoi(f->z[1]), et = atoi(f->z[2]), n = f->len[3], len = 0;
    const char *z = f->z[3];
    sqlite3_stmt *st = 0; sqlite3_value *v; const char *t; int nb;
    if( ef==SQLITE_UTF8 ){ while( len<n && z[len] ) len++; }
    else{ while( len+1<n && (z[len] || z[len+1]) ) len += 2; }
    if( !tdb ) sqlite3_open(":memory:", &tdb);
    sqlite3_prepare_v2(tdb, "SELECT ?", -1, &st, 0);
    sqlite3_bind_text64(st, 1, z, len, SQLITE_TRANSIENT, (unsigned char)ef);
    sqlite3_step(st);
    v = sqlite3_column_value(st, 0);
    if( et==SQLITE_UTF8 ){ t = (const char*)sqlite3_value_text(v); nb = sqlite3_value_bytes(v) + 1; }
    else if( et==SQLITE_UTF16LE ){ t = sqlite3_value_text16le(v); nb = sqlite3_value_bytes16(v) + 2; }
    else if( et==SQLITE_UTF16BE ){ t = sqlite3_value_text16be(v); nb = sqlite3_value_bytes16(v) + 2; }
    else{ t = sqlite3_value_text16(v); nb = sqlite3_value_bytes16(v) + 2; }
    fr_str(&o,"ok"); fr_add(&o, t, nb);
    sqlite3_finalize(st);
  }else if(!strcmp(c,"hasfile")){     /* hasfile DB DBNAME: is its file open? */
    sqlite3_file *fd = 0;
    sqlite3_file_control(getdb(f,1), f->z[2], SQLITE_FCNTL_FILE_POINTER, (void*)&fd);
    reply_rc(fd!=0 && fd->pMethods!=0); return 1;
  }else if(!strcmp(c,"icecube")){     /* icecube DB: SQLITE_DBCONFIG_MAINDBNAME "icecube" */
    reply_rc(sqlite3_db_config(getdb(f,1), SQLITE_DBCONFIG_MAINDBNAME, "icecube")); return 1;
  }else if(!strcmp(c,"ckpt")){        /* ckpt DB MODE ZDB: sqlite3_wal_checkpoint_v2 */
    int nLog = -555, nCkpt = -555;
    int rc = sqlite3_wal_checkpoint_v2(getdb(f,1), f->len[3] ? f->z[3] : 0,
                                       atoi(f->z[2]), &nLog, &nCkpt);
    fr_str(&o,"ok"); fr_int(&o,rc); fr_int(&o,nLog); fr_int(&o,nCkpt);
  }else if(!strcmp(c,"carrayptr")){   /* carrayptr STMT IDX INT...: bind_carray_intptr */
    int n = f->n - 3, j; int *x = malloc((n+1)*sizeof(int));
    for(j=0;j<n;j++) x[j] = atoi(f->z[3+j]);
    reply_rc(sqlite3_bind_pointer(getst(f,1), atoi(f->z[2]), x, "carray", free)); return 1;
  }else if(!strcmp(c,"carray")){      /* carray STMT IDX FLAGS TYPE V... */
    /* sqlite3_carray_bind of the values, as TYPE (CARRAY_*); none: an
    ** empty array.  Replies the result code and its sqlite3_errstr. */
    sqlite3_stmt *p = getst(f,1); int idx = atoi(f->z[2]);
    int fl = atoi(f->z[3]), ty = atoi(f->z[4]), n = f->n - 5, j, rc;
    void *a = 0;
    if( n<=0 ){
      rc = sqlite3_carray_bind(p, idx, (void*)"", 0, fl, SQLITE_STATIC);
    }else{
      if( ty==0 ){ int *x = malloc(sizeof(int)*n); for(j=0;j<n;j++) x[j] = atoi(f->z[5+j]); a = x; }
      else if( ty==1 ){ sqlite3_int64 *x = malloc(8*n); for(j=0;j<n;j++) x[j] = atoll(f->z[5+j]); a = x; }
      else if( ty==2 ){ double *x = malloc(8*n); for(j=0;j<n;j++) memcpy(&x[j], f->z[5+j], 8); a = x; }
      else if( ty==3 ){ char **x = malloc(sizeof(char*)*n);
        for(j=0;j<n;j++) x[j] = f->z[5+j][0]=='n' ? 0 : f->z[5+j]+1;   /* 'n': NULL, 't': text */
        a = x; }
      else { struct iovec *x = malloc(sizeof(struct iovec)*n);
        for(j=0;j<n;j++){ x[j].iov_base = f->z[5+j]; x[j].iov_len = f->len[5+j]; }
        a = x; }
      rc = sqlite3_carray_bind(p, idx, a, n, fl, SQLITE_TRANSIENT);
      free(a);
    }
    fr_str(&o,"ok"); fr_int(&o,rc); fr_str(&o, sqlite3_errstr(rc));
  }else if(!strcmp(c,"crashonwrite")){ /* crashonwrite N */
    devsymCrashOnWrite(atoi(f->z[1])); reply_rc(0); return 1;
  }else if(!strcmp(c,"devsym")){      /* devsym DC SECTORSIZE */
    devsymRegister(atoi(f->z[1]), atoi(f->z[2])); reply_rc(0); return 1;
  }else if(!strcmp(c,"stmtstatus")){  /* stmtstatus STMT OP RESET */
    fr_str(&o,"ok"); fr_int(&o, sqlite3_stmt_status(getst(f,1), atoi(f->z[2]), atoi(f->z[3])));
  }else if(!strcmp(c,"dbstatus")){    /* dbstatus DB OP RESET: sqlite3_db_status */
    int cur = 0, hi = 0;
    int rc = sqlite3_db_status(getdb(f,1), atoi(f->z[2]), &cur, &hi, atoi(f->z[3]));
    fr_str(&o,"ok"); fr_int(&o,rc); fr_int(&o,cur); fr_int(&o,hi);
  }else if(!strcmp(c,"nextstmt")){    /* nextstmt DB STMT: sqlite3_next_stmt */
    sqlite3_stmt *p = sqlite3_next_stmt(getdb(f,1), getst(f,2)); int h = 0;
    for(int i=1; p && i<nStmt; i++) if( aStmt[i]==p ){ h = i; break; }
    fr_str(&o,"ok"); fr_int(&o,h);
  }else if(!strcmp(c,"stmt_info")){   /* readonly busy explain */
    sqlite3_stmt *p = getst(f,1); fr_str(&o,"ok");
    fr_int(&o,sqlite3_stmt_readonly(p)); fr_int(&o,sqlite3_stmt_busy(p)); fr_int(&o,sqlite3_stmt_isexplain(p));
  }else if(!strcmp(c,"dbinfo")){      /* errcode xerrcode errmsg changes total lastid autocommit */
    sqlite3 *db = getdb(f,1); fr_str(&o,"ok");
    if( db==0 ){
      fr_int(&o,7); fr_int(&o,7); fr_str(&o,"out of memory");
      fr_int(&o,0); fr_int(&o,0); fr_int(&o,0); fr_int(&o,1);
      send(&o); fr_free(&o); return 1;
    }
    fr_int(&o,sqlite3_errcode(db)); fr_int(&o,sqlite3_extended_errcode(db)); fr_str(&o,sqlite3_errmsg(db));
    fr_int(&o,sqlite3_changes64(db)); fr_int(&o,sqlite3_total_changes64(db));
    fr_int(&o,sqlite3_last_insert_rowid(db)); fr_int(&o,sqlite3_get_autocommit(db));
  }else if(!strcmp(c,"function")){    /* function DB NAME NARG FLAGS ID */
    sqlite3 *db = getdb(f,1); long long id = atoll(f->z[5]);
    int rc = sqlite3_create_function(db, f->z[2], atoi(f->z[3]), atoi(f->z[4]), (void*)(intptr_t)id,
                                     id ? tclFunc : 0, 0, 0);
    reply_rc(rc); return 1;
  }else if(!strncmp(c,"intarray",8) && intarrayRequest(c, f, &o)){
    /* (intarray.c) */
  }else if(!strncmp(c,"crash",5) && crashRequest(c, f, &o)){
    /* (crash.c) */
  }else if(!strncmp(c,"quota",5) && quotaRequest(c, f, &o)){
    /* (quota.c) */
  }else if(!strcmp(c,"cksumreg")){    /* sqlite3_register_cksumvfs */
    extern int sqlite3_register_cksumvfs(const char*);
    reply_rc(sqlite3_register_cksumvfs(0)); return 1;
  }else if(!strcmp(c,"cksumunreg")){  /* sqlite3_unregister_cksumvfs */
    extern int sqlite3_unregister_cksumvfs(void);
    reply_rc(sqlite3_unregister_cksumvfs()); return 1;
  }else if(!strcmp(c,"mpxinit")){     /* mpxinit NAME MAKEDEFAULT */
    reply_rc(sqlite3_multiplex_initialize(f->len[1] ? f->z[1] : 0, atoi(f->z[2]))); return 1;
  }else if(!strcmp(c,"mpxshut")){     /* mpxshut FORCE */
    reply_rc(sqlite3_multiplex_shutdown(atoi(f->z[1]))); return 1;
  }else if(!strcmp(c,"superlock")){   /* superlock PATH VFS BUSYID: rc handle */
    void *p = 0; long long bid = atoll(f->z[3]);
    int rc = sqlite3demo_superlock(f->z[1], f->len[2] ? f->z[2] : 0, bid ? slBusy : 0,
                                   (void*)(intptr_t)bid, &p);
    int h = 0;
    if( rc==SQLITE_OK && nSuperlock<MAXH ){ h = nSuperlock++; aSuperlock[h] = p; }
    fr_str(&o,"ok"); fr_int(&o,rc); fr_int(&o,h);
  }else if(!strcmp(c,"superunlock")){ /* superunlock H */
    int h = atoi(f->z[1]);
    if( h>0 && h<MAXH && aSuperlock[h] ){ sqlite3demo_superunlock(aSuperlock[h]); aSuperlock[h] = 0; }
    fr_str(&o,"ok");
  }else if(!strcmp(c,"xferbind")){    /* xferbind STMT1 STMT2: sqlite3_transfer_bindings */
    fr_str(&o,"ok"); fr_int(&o, sqlite3_transfer_bindings(getst(f,1), getst(f,2)));
  }else if(!strcmp(c,"cf2")){         /* cf2 DB NAME NARG ENC FUNC STEP FINAL DESTROYID */
    long long did = atoll(f->z[8]);
    int rc = sqlite3_create_function_v2(getdb(f,1), f->z[2], atoi(f->z[3]), atoi(f->z[4]),
        (void*)(intptr_t)did, atoi(f->z[5]) ? cf2Nop : 0, atoi(f->z[6]) ? cf2Nop : 0,
        atoi(f->z[7]) ? cf2NopFinal : 0, cf2Destroy);
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"coll2")){       /* coll2 DB NAME CMPID DELID */
    sqlite3 *db = getdb(f,1);
    Coll2 *p = malloc(sizeof(Coll2)); p->cmp = atoll(f->z[3]); p->del = atoll(f->z[4]);
    int rc = sqlite3_create_collation_v2(db, f->z[2], 16, p, coll2Cmp, coll2Del);
    if( rc!=SQLITE_MISUSE ){
      fr_str(&o,"ok"); fr_str(&o,"sqlite3_create_collate_v2() failed to detect an invalid encoding");
    }else{
      sqlite3_create_collation_v2(db, f->z[2], SQLITE_UTF8, p, coll2Cmp, coll2Del);
      fr_str(&o,"ok"); fr_str(&o,"");
    }
  }else if(!strcmp(c,"shmlock")){     /* shmlock DB DBNAME EXCL UNLOCK OFFSET N: vfs_shmlock */
    sqlite3_file *pFd = 0;
    sqlite3_file_control(getdb(f,1), f->z[2], SQLITE_FCNTL_FILE_POINTER, (void*)&pFd);
    if( pFd==0 ){ fr_str(&o,"ok"); fr_int(&o,0); fr_int(&o,0); }
    else{
      int rc = pFd->pMethods->xShmLock(pFd, atoi(f->z[5]), atoi(f->z[6]),
          (atoi(f->z[3]) ? SQLITE_SHM_EXCLUSIVE : SQLITE_SHM_SHARED)
        | (atoi(f->z[4]) ? SQLITE_SHM_UNLOCK : SQLITE_SHM_LOCK));
      fr_str(&o,"ok"); fr_int(&o,1); fr_int(&o,rc);
    }
  }else if(!strcmp(c,"readmark")){    /* readmark DB DBNAME SLOT SET VALUE: vfs_set_readmark */
    /* Replies "ok" and: "v" and the value; "e" and an error code; "m"
    ** for an unmapped -shm; or "x" for no file. */
    sqlite3_file *pFd = 0; void volatile *pShm = 0;
    sqlite3_file_control(getdb(f,1), f->z[2], SQLITE_FCNTL_FILE_POINTER, (void*)&pFd);
    if( pFd==0 ){ fr_str(&o,"ok"); fr_str(&o,"x"); }
    else{
      int rc = pFd->pMethods->xShmMap(pFd, 0, 32*1024, 0, &pShm);
      if( rc!=SQLITE_OK ){ fr_str(&o,"ok"); fr_str(&o,"e"); fr_int(&o,rc); }
      else if( pShm==0 ){ fr_str(&o,"ok"); fr_str(&o,"m"); }
      else{
        unsigned int *aShm = (unsigned int*)pShm; int iOff = 12*2+1+atoi(f->z[3]);
        if( atoi(f->z[4]) ) aShm[iOff] = (unsigned int)atoi(f->z[5]);
        fr_str(&o,"ok"); fr_str(&o,"v"); fr_int(&o,(int)aShm[iOff]);
      }
    }
  }else if(!strcmp(c,"collate")){     /* collate DB NAME ID ?ENC? */
    sqlite3 *db = getdb(f,1); long long id = atoll(f->z[3]);
    int enc = f->n>4 ? atoi(f->z[4]) : SQLITE_UTF8;
    int rc = sqlite3_create_collation(db, f->z[2], enc, (void*)(intptr_t)((id<<2)|(enc&3)), id ? tclCmp : 0);
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"busy_timeout")){
    reply_rc(sqlite3_busy_timeout(getdb(f,1), atoi(f->z[2]))); return 1;
  }else if(!strcmp(c,"limit")){       /* limit DB ID NEW */
    fr_str(&o,"ok"); fr_int(&o, sqlite3_limit(getdb(f,1), atoi(f->z[2]), atoi(f->z[3])));
  }else if(!strcmp(c,"db_config")){   /* db_config DB OP VALUE */
    int v = -1;
    sqlite3 *db = getdb(f,1);
    /* (sqlite3_db_config() of no connection would crash: misuse.) */
    int rc = db ? sqlite3_db_config(db, atoi(f->z[2]), atoi(f->z[3]), &v) : SQLITE_MISUSE;
    fr_str(&o,"ok"); fr_int(&o,rc); fr_int(&o,v);
  }else if(!strcmp(c,"complete")){
    fr_str(&o,"ok"); fr_int(&o, sqlite3_complete(f->z[1]));
  }else if(!strcmp(c,"complete16")){  /* complete16 UTF16-TEXT */
    char *z = malloc(f->len[1] + 4);
    memcpy(z, f->z[1], f->len[1]); memset(z + f->len[1], 0, 4);
    fr_str(&o,"ok"); fr_int(&o, sqlite3_complete16(z));
    free(z);
  }else if(!strcmp(c,"interrupt")){
    sqlite3_interrupt(getdb(f,1)); reply_rc(0); return 1;
  }else if(!strcmp(c,"note")){        /* the name of the test that starts */
    /* TCLTEST_SNAPSHOT=NAME: copy the test directory's files when test NAME
    ** starts (compare with tclreplay's snapshot of the port). */
    if( tvfsTrace() ){ fprintf(tvfsTrace(), "%s...\n", f->z[1]); fflush(tvfsTrace()); }
    const char *z = getenv("TCLTEST_SNAPSHOT");
    if( z && !strcmp(z, f->z[1]) ){
      if( system("rm -rf /tmp/tcltest-snapshot-c && mkdir -p /tmp/tcltest-snapshot-c"
                 " && cp -p * /tmp/tcltest-snapshot-c/ 2>/dev/null") ){}
    }
    reply_rc(0); return 1;
  }else if(!strcmp(c,"xcodes")){      /* sqlite3_extended_result_codes */
    reply_rc(sqlite3_extended_result_codes(getdb(f,1), atoi(f->z[2]))); return 1;
  }else if(!strcmp(c,"pagerstats")){  /* pagerstats DB I: btree_pager_stats */
    sqlite3 *db = getdb(f,1); int a[11], i;
    if( db==0 || tcltest_pager_stats(db, atoi(f->z[2]), a) ){
      fr_str(&o,"err"); fr_int(&o,1); fr_str(&o,"no such b-tree");
    }else{
      fr_str(&o,"ok"); for(i=0; i<11; i++) fr_int(&o, a[i]);
    }
  }else if(!strcmp(c,"fts3paren")){   /* fts3paren get | fts3paren set V */
    /* sqlite_fts3_enable_parentheses (a variable test1.c links). */
    if( !strcmp(f->z[1],"set") ) sqlite3_fts3_enable_parentheses = atoi(f->z[2]);
    fr_str(&o,"ok"); fr_int(&o, sqlite3_fts3_enable_parentheses);
  }else if(!strcmp(c,"fts3incr")){    /* fts3incr ?CHUNKSIZE THRESHOLD? */
    /* fts3_configure_incr_load (fts3_test.c): the old values. */
    fr_str(&o,"ok"); fr_int(&o, test_fts3_node_chunksize);
    fr_int(&o, test_fts3_node_chunk_threshold);
    if( f->n>=3 ){
      test_fts3_node_chunksize = atoi(f->z[1]);
      test_fts3_node_chunk_threshold = atoi(f->z[2]);
    }
  }else if(!strcmp(c,"f3rank")){      /* install_fts3_rank_function DB */
    sqlite3_create_function(getdb(f,1), "rank", -1, SQLITE_UTF8, 0, tfRankFunc, 0, 0);
    fr_str(&o,"ok");
  }else if(!strcmp(c,"dropmods")){    /* sqlite3_drop_modules DB ?NAME...? */
    const char *az[64]; int i, n = 0;
    for(i=2; i<f->n && n<63; i++) az[n++] = f->z[i];
    az[n] = 0;
    sqlite3_drop_modules(getdb(f,1), f->n>2 ? az : 0);
    fr_str(&o,"ok");
  }else if(!strcmp(c,"stmtjournal")){ /* uses_stmt_journal STMT */
    fr_str(&o,"ok"); fr_int(&o, tcltest_uses_stmt_journal(getst(f,1)));
  }else if(!strcmp(c,"fts3testtok")){ /* fts3_test_tokenizer: its handle */
    sqlite3_int64 h = tcltest_fts3_test_tokenizer();
    fr_str(&o,"ok"); fr_tagged(&o, 'b', (const char*)&h, 8);
  }else if(!strcmp(c,"ioerr")){       /* ioerr get NAME | ioerr set NAME VALUE */
    /* The simulated I/O errors (test2.c links these to TCL variables). */
    static const char *azName[] = { "pending", "hit", "hardhit", "persist",
                                    "benign", "diskfull_pending", "diskfull" };
    int *aVar[] = { &sqlite3_io_error_pending, &sqlite3_io_error_hit,
                    &sqlite3_io_error_hardhit, &sqlite3_io_error_persist,
                    &sqlite3_io_error_benign, &sqlite3_diskfull_pending,
                    &sqlite3_diskfull };
    int i;
    for(i=0; i<7 && strcmp(f->z[2], azName[i]); i++){}
    if( i==7 ){ fr_str(&o,"err"); fr_int(&o,1); fr_str(&o,"no such variable"); }
    else{
      if( !strcmp(f->z[1],"set") ) *aVar[i] = atoi(f->z[3]);
      fr_str(&o,"ok"); fr_int(&o, *aVar[i]);
    }
  }else if(!strcmp(c,"prng")){        /* prng save|restore|reset */
    if( !strcmp(f->z[1],"reset") ){
      sqlite3_randomness(0, 0);   /* reset_prng_state */
    }else{
      sqlite3_test_control(!strcmp(f->z[1],"save") ? SQLITE_TESTCTRL_PRNG_SAVE
                                                   : SQLITE_TESTCTRL_PRNG_RESTORE);
    }
    reply_rc(0); return 1;
  }else if(!strcmp(c,"frmdir")){      /* frmdir DIR: delete a directory tree */
    nftw(f->z[1], rmEntry, 16, FTW_DEPTH|FTW_PHYS); reply_rc(0); return 1;
  }else if(!strcmp(c,"fdelete")){
    unlink(f->z[1]); reply_rc(0); return 1;
  }else if(!strcmp(c,"fsize")){
    struct stat st; fr_str(&o,"ok"); fr_int(&o, stat(f->z[1],&st)==0 ? (long long)st.st_size : -1);
  }else if(!strcmp(c,"fcopy")){       /* fcopy FROM TO */
    FILE *a = fopen(f->z[1],"rb"), *b = a ? fopen(f->z[2],"wb") : 0; int rc = 1;
    if(a && b){ char buf[8192]; size_t n; while((n=fread(buf,1,sizeof buf,a))>0) fwrite(buf,1,n,b); rc = 0; }
    if(a) fclose(a); if(b) fclose(b);
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"fread")){       /* fread FILE OFFSET N */
    FILE *a = fopen(f->z[1],"rb"); fr_str(&o,"ok");
    if(a){ long n = atol(f->z[3]); char *b = malloc(n+1); fseek(a, atol(f->z[2]), SEEK_SET);
      size_t got = fread(b,1,n,a); fr_add(&o,b,(int)got); free(b); fclose(a); }
    else fr_str(&o,"");
  }else if(!strcmp(c,"fwrite")){      /* fwrite FILE OFFSET DATA */
    FILE *a = fopen(f->z[1],"r+b"); if(!a) a = fopen(f->z[1],"w+b");
    int rc = 1;
    if(a){ fseek(a, atol(f->z[2]), SEEK_SET); fwrite(f->z[3],1,f->len[3],a); fclose(a); rc = 0; }
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"fput")){        /* fput FILE DATA: replace the file */
    FILE *a = fopen(f->z[1],"wb"); int rc = 1;
    if(a){ fwrite(f->z[2],1,f->len[2],a); fclose(a); rc = 0; }
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"frename")){
    reply_rc(rename(f->z[1], f->z[2])!=0); return 1;
  }else if(!strcmp(c,"flink")){       /* flink LINK TARGET: symbolic link */
    reply_rc(symlink(f->z[2], f->z[1])!=0); return 1;
  }else if(!strcmp(c,"fmkdir")){     /* fmkdir PATH: [file mkdir], parents too */
    char *z = f->z[1]; int rc = 0;
    for(char *p = z+1; *p; p++){
      if( *p=='/' ){ *p = 0; if( mkdir(z, 0777) && errno!=EEXIST ) rc = 1; *p = '/'; }
    }
    if( mkdir(z, 0777) && errno!=EEXIST ) rc = 1;
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"fchdir")){     /* fchdir PATH: [cd] */
    reply_rc(chdir(f->z[1])!=0); return 1;
  }else if(!strcmp(c,"ftruncate")){
    reply_rc(truncate(f->z[1], atol(f->z[2]))); return 1;
  }else if(!strncmp(c,"tvfs",4)){
    tvfsRequest(f, &o);
  }else if(!strcmp(c,"tclmod")){
    tvtRegister(f, &o);
  }else if(!strcmp(c,"autoinstall")){
    int rc = sqlite3_auto_extension((void(*)(void))registerTestFunctions);
    if( rc==SQLITE_OK ) rc = sqlite3_auto_extension((void(*)(void))Md5_Register);
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"resetautoext")){
    sqlite3_reset_auto_extension(); reply_rc(0); return 1;
  }else if(!strcmp(c,"hook")){
    hookRequest(f, &o);
  }else if(!strcmp(c,"bk_init")){
    bkInit(f, &o);
  }else if(!strcmp(c,"bk")){
    bkCmd(f, &o);
  }else if(!strcmp(c,"serialize")){
    dbSerialize(f, &o);
  }else if(!strcmp(c,"deserialize")){
    dbDeserialize(f, &o);
  }else if(!strcmp(c,"dbbackup")){
    dbBackup(f, &o);
  }else if(!strcmp(c,"dbrestore")){
    dbRestore(f, &o);
  }else if(!strcmp(c,"md5")){
    md5Request(f, &o);
  }else if(!strcmp(c,"md5file")){
    md5fileRequest(f, &o);
  }else if(!strcmp(c,"loadext")){
    loadExtRequest(f, &o);
  }else if(!strcmp(c,"shutdown")){    /* sqlite3_shutdown */
    reply_rc(sqlite3_shutdown()); return 1;
  }else if(!strcmp(c,"initialize")){  /* sqlite3_initialize */
    reply_rc(sqlite3_initialize()); return 1;
  }else if(!strcmp(c,"config")){      /* config uri|pmasz|threads N */
    const char *z = f->z[1]; int n = atoi(f->z[2]); int rc;
    if( !strcmp(z,"uri") ) rc = sqlite3_config(SQLITE_CONFIG_URI, n);
    else if( !strcmp(z,"pmasz") ) rc = sqlite3_config(SQLITE_CONFIG_PMASZ, (unsigned int)n);
    else if( !strcmp(z,"cis") ) rc = sqlite3_config(SQLITE_CONFIG_COVERING_INDEX_SCAN, n);
    else rc = sqlite3_config(n);   /* SINGLETHREAD, MULTITHREAD, SERIALIZED */
    reply_rc(rc); return 1;
  }else if(!strcmp(c,"t1func")){      /* t1func DB: sqlite3_create_function */
    reply_rc(t1CreateFunctions(getdb(f,1))); return 1;
  }else if(!strncmp(c,"blob_",5) && blobRequest(c, f, &o)){
    /* (blob.c) */
  }else if(!strcmp(c,"echomod")){
    echoRegister(f, &o);
  }else if(!strcmp(c,"declarevtab")){
    echoDeclareRequest(f, &o);
  }else if(!strcmp(c,"f5tapi")){
    f5tApiRequest(f, &o);
  }else if(!strcmp(c,"f5tfunc")){
    f5tCreateFunction(f, &o);
  }else if(!strcmp(c,"f5ttokenize")){
    f5tTokenizeRequest(f, &o);
  }else if(!strcmp(c,"f5tcreatetok")){
    f5tCreateTokRequest(f, &o);
  }else if(!strcmp(c,"f5ttoken")){
    f5tTokenRequest(f, &o);
  }else if(!strcmp(c,"f5tlocale")){
    f5tLocaleRequest(&o);
  }else if(!strcmp(c,"f5treg")){
    f5tRegRequest(f, &o);
  }else if(!strcmp(c,"bestindex")){
    tvtBestIndexRequest(f, &o);
  }else{
    fr_str(&o,"err"); fr_int(&o,1); fr_str(&o,"harness: unknown request");
  }
  send(&o); fr_free(&o);
  return 1;
}

static int serve(Frame *done){
  Frame f = {0};
  while(recv(&f)){
    if(f.n==0){ fr_free(&f); continue; }
    if(!handle(&f)){ *done = f; return 1; }
    fr_free(&f);
  }
  return 0;
}

/* "Now" is fixed: 2026-12-12 12:00:00 UTC (and the harness runs with
** TZ=UTC), so date('now') gives the same result in every run. */
static int fixedTime(sqlite3_vfs *v, sqlite3_int64 *p){ (void)v; *p = 212663836800000LL; return 0; }

static int fixedTimeReal(sqlite3_vfs *v, double *p){ (void)v; *p = 212663836800000LL/86400000.0; return 0; }

int main(int argc, char **argv){
  if(argc>1) logf = fopen(argv[1],"wb");
  sqlite3_initialize();
  sqlite3_vfs_find(0)->xCurrentTimeInt64 = fixedTime;
  sqlite3_vfs_find(0)->xCurrentTime = fixedTimeReal;   /* (testvfs uses it) */
  sqlite3_test_control(SQLITE_TESTCTRL_PRNG_SEED, 1, (sqlite3*)0);
  Frame d = {0};
  serve(&d);
  fr_free(&d);
  if(logf) fclose(logf);
  return 0;
}
