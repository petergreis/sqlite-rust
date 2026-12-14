/*
** For the benchmark only: the functions SQLite's test/speedtest1.c calls
** that the port's C interface (crates/capi) does not have, so the same
** program can be linked with the port.  The printf family (variadic, which
** stable Rust cannot define) is done here in C, with SQLite's %q, %Q and %w;
** the rest are what speedtest1's default options need: a VFS to read the
** clock from and to delete the database with, and no-ops for configuration,
** status and tracing it uses only with other options.
**
** Compiled against SQLite's own sqlite3.h (for sqlite3_vfs and the
** constants).  Not part of the port.
*/
#include <ctype.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/time.h>
#include <unistd.h>
#include "sqlite3.h"

/* ---- printf ---------------------------------------------------------- */

typedef struct Buf { char *z; size_t n, cap; } Buf;

static void put(Buf *b, const char *z, size_t n){
  if( b->n + n + 1 > b->cap ){
    size_t cap = (b->n + n + 1)*2 + 32;
    char *zNew = sqlite3_realloc64(b->z, cap);
    if( zNew==0 ) return;
    b->z = zNew; b->cap = cap;
  }
  memcpy(b->z + b->n, z, n);
  b->n += n;
  b->z[b->n] = 0;
}

/* Format zFmt into a new buffer from sqlite3_malloc: C's conversions, and
** SQLite's %q (quote doubled), %Q (quoted, or NULL) and %w (" doubled). */
static char *vformat(const char *zFmt, va_list ap){
  Buf b = {0, 0, 0};
  const char *p = zFmt;
  put(&b, "", 0);
  while( *p ){
    const char *zStart;
    char spec[64];
    char tmp[512];
    int nLong = 0;
    if( *p!='%' ){
      const char *q = strchr(p, '%');
      size_t n = q ? (size_t)(q-p) : strlen(p);
      put(&b, p, n);
      p += n;
      continue;
    }
    zStart = p++;
    if( *p=='%' ){ put(&b, "%", 1); p++; continue; }
    while( *p && strchr("-+ #0!,", *p) ) p++;
    while( isdigit((unsigned char)*p) || *p=='.' || *p=='*' ) p++;
    while( *p=='l' ){ nLong++; p++; }
    if( *p==0 ) break;
    if( (size_t)(p - zStart + 2) >= sizeof(spec) ){ p++; continue; }
    memcpy(spec, zStart, p - zStart + 1);
    spec[p - zStart + 1] = 0;
    {   /* SQLite's "!" flag only changes rounding details: drop it */
      char *x = strchr(spec, '!');
      if( x ) memmove(x, x+1, strlen(x));
    }
    switch( *p ){
      case 'q': case 'Q': case 'w': {
        const char *z = va_arg(ap, const char*);
        char q = *p=='w' ? '"' : '\'';
        if( z==0 ){
          put(&b, *p=='Q' ? "NULL" : "(NULL)", *p=='Q' ? 4 : 6);
          break;
        }
        if( *p=='Q' ) put(&b, "'", 1);
        for(; *z; z++){
          put(&b, z, 1);
          if( *z==q ) put(&b, z, 1);
        }
        if( *p=='Q' ) put(&b, "'", 1);
        break;
      }
      case 'z': {
        char *z = va_arg(ap, char*);
        if( z ){ put(&b, z, strlen(z)); sqlite3_free(z); }
        break;
      }
      case 's': {
        const char *z = va_arg(ap, const char*);
        int n = snprintf(0, 0, spec, z ? z : "(null)");
        char *big = n>=0 ? malloc(n+1) : 0;
        if( big ){
          snprintf(big, n+1, spec, z ? z : "(null)");
          put(&b, big, n);
          free(big);
        }
        break;
      }
      case 'd': case 'i': case 'u': case 'x': case 'X': case 'o': case 'c': {
        int n;
        if( nLong>=2 ) n = snprintf(tmp, sizeof(tmp), spec, va_arg(ap, long long));
        else if( nLong==1 ) n = snprintf(tmp, sizeof(tmp), spec, va_arg(ap, long));
        else n = snprintf(tmp, sizeof(tmp), spec, va_arg(ap, int));
        put(&b, tmp, n<(int)sizeof(tmp) ? n : (int)sizeof(tmp)-1);
        break;
      }
      case 'f': case 'g': case 'G': case 'e': case 'E': {
        int n = snprintf(tmp, sizeof(tmp), spec, va_arg(ap, double));
        put(&b, tmp, n<(int)sizeof(tmp) ? n : (int)sizeof(tmp)-1);
        break;
      }
      case 'p': {
        int n = snprintf(tmp, sizeof(tmp), spec, va_arg(ap, void*));
        put(&b, tmp, n);
        break;
      }
      default:
        put(&b, zStart, p - zStart + 1);
    }
    p++;
  }
  return b.z;
}

char *sqlite3_vmprintf(const char *zFmt, va_list ap){
  return vformat(zFmt, ap);
}
char *sqlite3_mprintf(const char *zFmt, ...){
  va_list ap; char *z;
  va_start(ap, zFmt); z = vformat(zFmt, ap); va_end(ap);
  return z;
}
char *sqlite3_snprintf(int n, char *zBuf, const char *zFmt, ...){
  va_list ap; char *z;
  if( n<=0 ) return zBuf;
  va_start(ap, zFmt); z = vformat(zFmt, ap); va_end(ap);
  if( z ){
    size_t k = strlen(z);
    if( k>=(size_t)n ) k = n-1;
    memcpy(zBuf, z, k);
    zBuf[k] = 0;
    sqlite3_free(z);
  }else{
    zBuf[0] = 0;
  }
  return zBuf;
}

/* ---- strings --------------------------------------------------------- */

int sqlite3_stricmp(const char *a, const char *b){
  for(;; a++, b++){
    int x = tolower((unsigned char)*a), y = tolower((unsigned char)*b);
    if( x!=y || x==0 ) return x - y;
  }
}

/* Glob with * and ? (all speedtest1 needs). */
int sqlite3_strglob(const char *zGlob, const char *z){
  if( *zGlob==0 ) return *z!=0;
  if( *zGlob=='*' ){
    for(;; z++){
      if( sqlite3_strglob(zGlob+1, z)==0 ) return 0;
      if( *z==0 ) return 1;
    }
  }
  if( *z==0 ) return 1;
  if( *zGlob!='?' && *zGlob!=*z ) return 1;
  return sqlite3_strglob(zGlob+1, z+1);
}

/* ---- a VFS for the clock and for deleting the database -------------- */

static int shimCurrentTimeInt64(sqlite3_vfs *v, sqlite3_int64 *pT){
  struct timeval tv;
  (void)v;
  gettimeofday(&tv, 0);
  *pT = (sqlite3_int64)210866760000000LL
      + (sqlite3_int64)tv.tv_sec*1000 + tv.tv_usec/1000;
  return 0;
}
static int shimCurrentTime(sqlite3_vfs *v, double *pR){
  sqlite3_int64 t;
  shimCurrentTimeInt64(v, &t);
  *pR = t/86400000.0;
  return 0;
}
static int shimDelete(sqlite3_vfs *v, const char *z, int sync){
  (void)v; (void)sync;
  unlink(z);
  return 0;
}
static sqlite3_vfs shimVfs;

sqlite3_vfs *sqlite3_vfs_find(const char *zName){
  (void)zName;
  shimVfs.iVersion = 2;
  shimVfs.zName = "port-shim";
  shimVfs.xDelete = shimDelete;
  shimVfs.xCurrentTime = shimCurrentTime;
  shimVfs.xCurrentTimeInt64 = shimCurrentTimeInt64;
  return &shimVfs;
}

/* ---- options speedtest1 has but does not use by default ------------- */

int sqlite3_config(int op, ...){ (void)op; return SQLITE_OK; }
int sqlite3_db_config(sqlite3 *db, int op, ...){ (void)db; (void)op; return SQLITE_OK; }
int sqlite3_test_control(int op, ...){ (void)op; return 0; }
int sqlite3_file_control(sqlite3 *db, const char *z, int op, void *p){
  (void)db; (void)z; (void)op; (void)p;
  return SQLITE_NOTFOUND;
}
int sqlite3_status(int op, int *pCur, int *pHi, int reset){
  (void)op; (void)reset; *pCur = 0; *pHi = 0; return SQLITE_OK;
}
int sqlite3_db_status(sqlite3 *db, int op, int *pCur, int *pHi, int reset){
  (void)db; (void)op; (void)reset; *pCur = 0; *pHi = 0; return SQLITE_OK;
}
void *sqlite3_trace(sqlite3 *db, void (*x)(void*,const char*), void *p){
  (void)db; (void)x; (void)p; return 0;
}
int sqlite3_compileoption_used(const char *z){ (void)z; return 0; }
int sqlite3_db_release_memory(sqlite3 *db){ (void)db; return 0; }
int sqlite3_register_cksumvfs(const char *z){ (void)z; return 0; }
