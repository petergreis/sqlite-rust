/*
** Golden-data generator for the Rust port.
**
** This program compiles the original C functions (cut out of the SQLite
** source by extract.py) with a few small shims, runs them over a large set
** of generated inputs, and writes the results to text files.  The Rust tests
** in crates/sqlite3/tests/ read those files and check that the port gives
** identical answers.
**
** Build and run with tools/golden/run.sh.  Every input is either written out
** here or produced by a fixed-seed generator, so the output is reproducible.
*/
#include <assert.h>
#include <stdarg.h>
#include <math.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* ---- The pieces of sqliteInt.h the extracted code needs ---------------- */
typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;
typedef int64_t i64;
typedef int16_t i16;
typedef i16 LogEst;
typedef int64_t sqlite3_int64;
typedef int64_t sqlite_int64;
typedef uint64_t sqlite3_uint64;
typedef uint64_t sqlite_uint64;
#define SQLITE_ASCII 1
#define SQLITE_OK 0
#define SQLITE_ERROR 1
#define SQLITE_NOMEM_BKPT 7
#define SQLITE_EMPTY 16
#define SQLITE_UTF8 1
#define SQLITE_UTF16LE 2
#define SQLITE_UTF16BE 3
#define SQLITE_UTF16NATIVE SQLITE_UTF16LE
#define SQLITE_BYTEORDER 1234
#define GCC_VERSION 13000000
#define MSVC_VERSION 0
#define SQLITE_OPT_INLINE
#define SQLITE_NOINLINE __attribute__((noinline))
#define SQLITE_WSD
#define SQLITE_U64_DIGITS 20
#define SQLITE_MAX_U32 ((((u64)1)<<32)-1)
#define LARGEST_INT64  (0xffffffff|(((i64)0x7fffffff)<<32))
#define LARGEST_UINT64 (0xffffffff|(((u64)0xffffffff)<<32))
#define SMALLEST_INT64 (((i64)-1) - LARGEST_INT64)
#define TWO_BYTE_ALIGNMENT(X) 1
#define SQLITE_DIGIT_SEPARATOR '_'
#define testcase(X)
#define ALWAYS(X) (X)
#define NEVER(X) (X)
#define deliberate_fall_through __attribute__((fallthrough));
#define UINT64_C(x) x##ULL
#define sqlite3IsNaN(X) isnan(X)

extern const unsigned char sqlite3UpperToLower[];
extern const unsigned char sqlite3CtypeMap[256];
#define sqlite3Toupper(x)  ((x)&~(sqlite3CtypeMap[(unsigned char)(x)]&0x20))
#define sqlite3Isspace(x)   (sqlite3CtypeMap[(unsigned char)(x)]&0x01)
#define sqlite3Isalnum(x)   (sqlite3CtypeMap[(unsigned char)(x)]&0x06)
#define sqlite3Isalpha(x)   (sqlite3CtypeMap[(unsigned char)(x)]&0x02)
#define sqlite3Isdigit(x)   (sqlite3CtypeMap[(unsigned char)(x)]&0x04)
#define sqlite3Isxdigit(x)  (sqlite3CtypeMap[(unsigned char)(x)]&0x08)
#define sqlite3Tolower(x)   (sqlite3UpperToLower[(unsigned char)(x)])
#define sqlite3Isquote(x)   (sqlite3CtypeMap[(unsigned char)(x)]&0x80)
#define SQLITE_SKIP_UTF8(zIn) {                        \
  if( (*(zIn++))>=0xc0 ){                              \
    while( (*zIn & 0xc0)==0x80 ){ zIn++; }             \
  }                                                    \
}
#define sqlite3StrNICmp sqlite3_strnicmp
int sqlite3_strnicmp(const char*, const char*, int);
int sqlite3StrICmp(const char*, const char*);
#define UpperToLower sqlite3UpperToLower
u8 sqlite3HexToInt(int h);
i64 sqlite3GetToken(const unsigned char*, int*);

typedef struct FpDecode FpDecode;
struct FpDecode {
  int n; int iDP; char *z; char zBuf[SQLITE_U64_DIGITS+1]; char sign; char isSpecial;
};

/* Shims for the parts of util.c that need a database connection. */
typedef struct sqlite3 { u8 eOpenState; int aLimit[12]; } sqlite3;
#define SQLITE_STATE_OPEN 0x76
#define SQLITE_STATE_SICK 0xba
#define SQLITE_STATE_BUSY 0x6d
#define SQLITE_MISUSE 21
static void sqlite3_log(int e, const char *z, ...){ (void)e; (void)z; }
/* An allocator like SQLite's default (mem1.c without malloc_usable_size):
** sizes are rounded up to a multiple of 8 and remembered in a header.
** sqlite3DbMallocSize() reports the rounded size, which feeds into the
** StrAccum growth arithmetic, so the Rust port models the same rounding. */
static void *hMalloc(size_t n){
  size_t r = (n+7)&~(size_t)7; char *p = malloc(r+8);
  *(size_t*)p = r; return p+8;
}
static void hFree(void *p){ if( p ) free((char*)p-8); }
static void *hRealloc(void *p, size_t n){
  size_t r; char *q;
  if( p==0 ) return hMalloc(n);
  r = (n+7)&~(size_t)7; q = realloc((char*)p-8, r+8);
  *(size_t*)q = r; return q+8;
}
static int hSize(void *p){ return p ? (int)*(size_t*)((char*)p-8) : 0; }
#define sqlite3DbMallocRawNN(D,N) hMalloc(N)
int sqlite3SafetyCheckSickOrOk(sqlite3*);

/* Shims for bitvec.c and random.c. */
#define sqlite3MallocZero(N) memset(hMalloc(N),0,(N))
#define sqlite3_malloc64(N) hMalloc(N)
#define sqlite3_malloc(N) hMalloc(N)
#define sqlite3_free(P) hFree(P)
#define sqlite3Realloc(P,N) hRealloc((P),(N))
#define sqlite3DbRealloc(D,P,N) hRealloc((P),(N))
#define sqlite3DbMallocRaw(D,N) hMalloc(N)
#define sqlite3DbMallocSize(D,P) hSize(P)
#define sqlite3DbFree(D,P) hFree(P)
#define sqlite3StackAllocRaw(D,N) hMalloc(N)
#define sqlite3StackFree(D,P) hFree(P)

/* Shims for printf.c */
#define SQLITE_NOMEM 7
#define SQLITE_TOOBIG 18
#define SQLITE_LIMIT_LENGTH 0
#define SQLITE_MAX_LENGTH 1000000000
#define SQLITE_PRINTF_INTERNAL 0x01
#define SQLITE_PRINTF_SQLFUNC  0x02
#define SQLITE_PRINTF_MALLOCED 0x04
#define isMalloced(X)  (((X)->printfFlags & SQLITE_PRINTF_MALLOCED)!=0)
#define MAX(A,B) ((A)>(B)?(A):(B))
#define SMXV(n) ((((i64)1)<<(sizeof(n)*8-1))-1)
#define ArraySize(X) ((int)(sizeof(X)/sizeof(X[0])))
#define sqlite3Strlen30(z) ((int)(0x3fffffff&strlen(z)))
typedef struct sqlite3_str sqlite3_str;
struct sqlite3_str {
  sqlite3 *db; char *zText; u32 nAlloc; u32 mxAlloc; u32 nChar; u8 accError; u8 printfFlags;
};
typedef sqlite3_str StrAccum;
static sqlite3_str sqlite3OomStr;
typedef struct sqlite3_value sqlite3_value;
typedef struct PrintfArguments { int nArg; int nUsed; sqlite3_value **apArg; } PrintfArguments;
static i64 sqlite3_value_int64(sqlite3_value *v){ (void)v; return 0; }
static double sqlite3_value_double(sqlite3_value *v){ (void)v; return 0.0; }
static const unsigned char *sqlite3_value_text(sqlite3_value *v){ (void)v; return 0; }
static int sqlite3ErrorToParser(sqlite3 *db, int e){ (void)db; return e; }
void sqlite3_str_reset(sqlite3_str*);
int sqlite3StrAccumEnlarge(sqlite3_str*, i64);
int sqlite3StrAccumEnlargeIfNeeded(sqlite3_str*, i64);
void sqlite3_str_append(sqlite3_str*, const char*, int);
void sqlite3_str_appendchar(sqlite3_str*, int, char);
void sqlite3_str_appendall(sqlite3_str*, const char*);
int sqlite3_str_length(sqlite3_str*);
int sqlite3_str_errcode(sqlite3_str*);
char *sqlite3_str_value(sqlite3_str*);
void sqlite3StrAccumInit(StrAccum*, sqlite3*, char*, int, int);
char *sqlite3StrAccumFinish(StrAccum*);
void sqlite3_str_vappendf(sqlite3_str*, const char*, va_list);
int sqlite3AppendOneUtf8Character(char*, u32);
typedef struct sqlite3_mutex sqlite3_mutex;
typedef struct sqlite3_vfs sqlite3_vfs;
#define SQLITE_THREADSAFE 0
#define sqlite3_initialize() 0
#define sqlite3_mutex_enter(M)
#define sqlite3_mutex_leave(M)
#define sqlite3_vfs_find(X) ((sqlite3_vfs*)1)
static void sqlite3OsRandomness(sqlite3_vfs *v, int n, char *z){
  int i; (void)v;
  for(i=0; i<n; i++) z[i] = (char)(i*7+3);   /* fixed seed bytes */
}
void sqlite3_randomness(int N, void *pBuf);
typedef struct Bitvec Bitvec;

#include "parse.h"
#include "extracted_tables.c"
#include "extracted_util.c"
#include "extracted_utf.c"
static int sqlite3ParserFallback(int iToken);
#include "extracted_tokenize.c"
#define IdChar(C)  ((sqlite3CtypeMap[(unsigned char)C]&0x46)!=0)
#include "extracted_complete.c"
#include "extracted_random.c"
#include "extracted_bitvec.c"
#include "extracted_printf.c"
#define sqlite3Malloc(N) hMalloc(N)
#define sqlite3MallocSize(P) hSize(P)
#define sqlite3BeginBenignMalloc()
#define sqlite3EndBenignMalloc()
#define SQLITE_MALLOC_SOFT_LIMIT 1024
#include "hash.h"
#include "extracted_hash.c"
#include "fallback.h"   /* yyFallback[] from the generated parse.c */
static int sqlite3ParserFallback(int iToken){
  if( iToken<(int)(sizeof(yyFallback)/sizeof(yyFallback[0])) ) return yyFallback[iToken];
  return 0;
}

/* ---- Deterministic input generator ------------------------------------ */
static u64 rngState = 0x9E3779B97F4A7C15ULL;
static u64 rnd(void){
  u64 x = rngState;
  x ^= x >> 12; x ^= x << 25; x ^= x >> 27;
  rngState = x;
  return x * 0x2545F4914F6CDD1DULL;
}
static int rndInt(int n){ return (int)(rnd() % (u64)n); }

static void hexOut(FILE *f, const void *p, int n){
  const unsigned char *z = p; int i;
  if( n==0 ){ fputc('-', f); return; }
  for(i=0; i<n; i++) fprintf(f, "%02x", z[i]);
}

static FILE *openOut(const char *dir, const char *name){
  char path[4096];
  FILE *f;
  snprintf(path, sizeof(path), "%s/%s", dir, name);
  f = fopen(path, "w");
  if( f==0 ){ perror(path); exit(1); }
  fprintf(f, "# Generated by tools/golden/golden.c from SQLite 3.54.1. Do not edit.\n");
  return f;
}

/* Random numeric-looking text. */
static void randomNumberText(char *z, int nMax){
  static const char *aPiece[] = {
    "0","1","9","12","007","123456789","9223372036854775807","9223372036854775808",
    "18446744073709551615","99999999999999999999999",".",".", "e","E","e+","e-","E-","+",
    "-"," ","  ","\t","\n","x","0x","0X","ff","abc","_","1_000","inf","nan","\v","\f",
    "4294967295","4294967296","2147483647","2147483648","e308","e-308","e-324","e400",
    "17976931348623157","22250738585072014", "49.47", "0.1", "1e", "--", "5e-", "\xc3\xa9"
  };
  int n = 1 + rndInt(6);
  int i;
  z[0] = 0;
  for(i=0; i<n; i++){
    const char *p = aPiece[rndInt(sizeof(aPiece)/sizeof(aPiece[0]))];
    if( (int)(strlen(z)+strlen(p)) < nMax-1 ) strcat(z, p);
  }
}

static double randomDouble(void){
  switch( rndInt(5) ){
    case 0: { u64 b = rnd(); double d; memcpy(&d,&b,8); return d; }
    case 1: return (double)(i64)rnd() / (double)(1 + rndInt(1000000));
    case 2: return pow(10.0, (rndInt(700)-350)) * (rndInt(100000)+1) / 1000.0;
    case 3: { u64 b = rnd() & 0x000fffffffffffffULL; double d; memcpy(&d,&b,8); return d; }
    default: return (rndInt(2000000)-1000000) / 100.0;
  }
}

/* ---- atof / atoi -------------------------------------------------------- */
static void genAtof(const char *dir){
  FILE *f = openOut(dir, "atof.txt");
  static const char *aFixed[] = {
    "", " ", "0", "-0", "+0", "0.0", ".0", "0.", ".", "-.", "+.", "1", "-1", "1.5",
    "  1.5  ", "1.5x", "1e", "1e+", "1e-", "1e5", "1E5", "1e+5", "1e-5", ".5", "5.",
    "-.5e-3", "3500000000000000.2500001", "1e308", "1.7976931348623157e308",
    "1.7976931348623159e308", "1e309", "4.9e-324", "2.4703282292062327e-324",
    "2.4703282292062328e-324", "1e-400", "2.2250738585072011e-308",
    "2.2250738585072014e-308", "123456789012345678901234567890",
    "0.000000000000000000000000000001", "9007199254740993", "1e10000000",
    "1e-10000000", "   -  1", "- 1", "1 2", "1\t", "\n1", "\v1", "0x10", "1_000", NULL
  };
  char z[200];
  int i, k;
  for(k=0; aFixed[k]; k++){
    double r; int rc = sqlite3AtoF(aFixed[k], &r); u64 b; memcpy(&b,&r,8);
    hexOut(f, aFixed[k], (int)strlen(aFixed[k])); fprintf(f, " %d %016llx\n", rc, (unsigned long long)b);
  }
  for(i=0; i<16000; i++){
    if( i%2 ){
      double d = randomDouble();
      if( isnan(d) || isinf(d) ) d = 1.0;
      switch( rndInt(5) ){
        case 0: snprintf(z, sizeof(z), "%.17g", d); break;
        case 1: snprintf(z, sizeof(z), "%.32e", d); break;
        case 2: snprintf(z, sizeof(z), "%.15g", d); break;
        case 3: snprintf(z, sizeof(z), "%.3f", fmod(d, 1e30)); break;
        default: snprintf(z, sizeof(z), "%.20e", d); break;
      }
    }else{
      randomNumberText(z, 60);
    }
    {
      double r; int rc = sqlite3AtoF(z, &r); u64 b; memcpy(&b,&r,8);
      hexOut(f, z, (int)strlen(z)); fprintf(f, " %d %016llx\n", rc, (unsigned long long)b);
    }
  }
  fclose(f);
}

static void genAtoi(const char *dir){
  FILE *f = openOut(dir, "atoi.txt");
  char z[200];
  unsigned char w[400];
  int i, k;
  for(i=0; i<6000; i++){
    i64 v = 0; int rc, n;
    if( i%7==0 ){
      snprintf(z, sizeof(z), "%s%lld%s", rndInt(2)?" -":"", (long long)rnd()>>rndInt(64), rndInt(3)?"":" x");
    }else{
      randomNumberText(z, 60);
    }
    n = (int)strlen(z);
    /* sqlite3Atoi64 in UTF-8 */
    rc = sqlite3Atoi64(z, &v, n, SQLITE_UTF8);
    fprintf(f, "a8 "); hexOut(f, z, n); fprintf(f, " %d %lld\n", rc, (long long)v);
    /* and in UTF-16LE / BE, sometimes with a non-ASCII unit */
    for(k=0; k<n; k++){ w[2*k] = z[k]; w[2*k+1] = 0; }
    if( n>0 && rndInt(5)==0 ){ w[2*rndInt(n)+1] = 0x26; }
    rc = sqlite3Atoi64((char*)w, &v, 2*n, SQLITE_UTF16LE);
    fprintf(f, "a16le "); hexOut(f, w, 2*n); fprintf(f, " %d %lld\n", rc, (long long)v);
    for(k=0; k<n; k++){ unsigned char t = w[2*k]; w[2*k] = w[2*k+1]; w[2*k+1] = t; }
    rc = sqlite3Atoi64((char*)w, &v, 2*n, SQLITE_UTF16BE);
    fprintf(f, "a16be "); hexOut(f, w, 2*n); fprintf(f, " %d %lld\n", rc, (long long)v);
    /* sqlite3DecOrHexToI64 */
    if( rndInt(3)==0 ){
      snprintf(z, sizeof(z), "0%c%s%llx%s", rndInt(2)?'x':'X', rndInt(5)?"":"0000",
               (unsigned long long)(rnd()>>rndInt(64)), rndInt(4)?"":"g");
      if( rndInt(6)==0 ) strcat(z, "f");   /* sometimes 17 hex digits */
    }
    rc = sqlite3DecOrHexToI64(z, &v);
    fprintf(f, "dh "); hexOut(f, z, (int)strlen(z)); fprintf(f, " %d %lld\n", rc, (long long)v);
    {
      int x = 12345; u32 u = 777;
      int ok = sqlite3GetInt32(z, &x);
      fprintf(f, "i32 "); hexOut(f, z, (int)strlen(z)); fprintf(f, " %d %d\n", ok, ok ? x : 0);
      ok = sqlite3GetUInt32(z, &u);
      fprintf(f, "u32 "); hexOut(f, z, (int)strlen(z)); fprintf(f, " %d %u\n", ok, u);
    }
  }
  fclose(f);
}

/* ---- FpDecode ----------------------------------------------------------- */
static void genFpDecode(const char *dir){
  static const int aRound[] = {-30,-20,-10,-6,-3,-1,0,1,2,5,6,10,15,16,17,18,19,20,25};
  static const double aFixed[] = {
    0.0, -0.0, 1.0, -1.0, 0.1, 0.5, 49.47, 1e100, 1e-100, 123456789.0, 0.999999999,
    9.5, 0.05, 1e308, 4.9e-324, 2.2250738585072014e-308, 1e22, 1e23, 3.14159265358979
  };
  FILE *f = openOut(dir, "fpdecode.txt");
  int i, j;
  for(i=0; i<6000; i++){
    double d;
    int iRound, mx;
    if( i < (int)(sizeof(aFixed)/sizeof(aFixed[0]))*4 ){
      d = aFixed[i/4];
    }else if( i%97==0 ){
      d = (i%2) ? INFINITY : -INFINITY;
    }else if( i%101==0 ){
      d = NAN;
    }else{
      d = randomDouble();
    }
    for(j=0; j<3; j++){
      FpDecode s;
      u64 b;
      iRound = aRound[rndInt(sizeof(aRound)/sizeof(aRound[0]))];
      mx = rndInt(2) ? 16 : 20;
      memset(&s, 0, sizeof(s));
      sqlite3FpDecode(&s, d, iRound, mx);
      memcpy(&b, &d, 8);
      fprintf(f, "%016llx %d %d %c %d ", (unsigned long long)b, iRound, mx, s.sign, s.isSpecial);
      hexOut(f, s.z, s.n);
      fprintf(f, " %d\n", s.iDP);
    }
  }
  fclose(f);
}

/* ---- varints, LogEst, case-insensitive compare --------------------------- */
static void genVarint(const char *dir){
  FILE *f = openOut(dir, "varint.txt");
  int i;
  for(i=0; i<10000; i++){
    u64 v = rnd() >> rndInt(64);
    unsigned char buf[16];
    u64 out; u32 o32;
    int n = sqlite3PutVarint(buf, v);
    int n2 = sqlite3GetVarint(buf, &out);
    int n3;
    assert( n==n2 && out==v );
    n3 = (buf[0]<0x80) ? (o32 = buf[0], 1) : sqlite3GetVarint32(buf, &o32);
    fprintf(f, "%016llx ", (unsigned long long)v); hexOut(f, buf, n);
    fprintf(f, " %d %u %d\n", sqlite3VarintLen(v), o32, n3);
  }
  /* Decoding arbitrary bytes, including the 9-byte form. */
  for(i=0; i<5000; i++){
    unsigned char buf[9];
    int k; u64 out; u32 o32; int n, n3;
    for(k=0; k<9; k++) buf[k] = (unsigned char)(rnd() | (rndInt(4) ? 0x80 : 0));
    n = sqlite3GetVarint(buf, &out);
    n3 = (buf[0]<0x80) ? (o32 = buf[0], 1) : sqlite3GetVarint32(buf, &o32);
    fprintf(f, "get "); hexOut(f, buf, 9);
    fprintf(f, " %d %016llx %d %u\n", n, (unsigned long long)out, n3, o32);
  }
  fclose(f);
}

static void genLogEst(const char *dir){
  FILE *f = openOut(dir, "logest.txt");
  int i;
  for(i=0; i<5000; i++){
    u64 x = (i<100) ? (u64)i : (rnd() >> rndInt(64));
    fprintf(f, "est %llu %d\n", (unsigned long long)x, sqlite3LogEst(x));
  }
  for(i=-100; i<700; i++){
    fprintf(f, "toint %d %llu\n", i, (unsigned long long)sqlite3LogEstToInt((LogEst)i));
  }
  for(i=0; i<3000; i++){
    LogEst a = (LogEst)(rndInt(1300)-100), b = (LogEst)(rndInt(1300)-100);
    fprintf(f, "add %d %d %d\n", a, b, sqlite3LogEstAdd(a,b));
  }
  for(i=0; i<3000; i++){
    double d = fabs(randomDouble());
    u64 b; memcpy(&b,&d,8);
    if( isnan(d) || isinf(d) ) continue;
    fprintf(f, "dbl %016llx %d\n", (unsigned long long)b, sqlite3LogEstFromDouble(d));
  }
  fclose(f);
}

static void genStrings(const char *dir){
  FILE *f = openOut(dir, "strings.txt");
  static const char zAlpha[] = "aAbBzZ_[]@`{\xc3\xa9\x01";
  int i, k;
  for(i=0; i<5000; i++){
    char a[8], b[8];
    int na = rndInt(6), nb = rndInt(6), n = rndInt(7) - 1;
    for(k=0; k<na; k++) a[k] = zAlpha[rndInt(sizeof(zAlpha)-1)];
    a[na] = 0;
    for(k=0; k<nb; k++) b[k] = (k<na && rndInt(3)) ? a[k] : zAlpha[rndInt(sizeof(zAlpha)-1)];
    b[nb] = 0;
    fprintf(f, "icmp "); hexOut(f, a, na); fputc(' ', f); hexOut(f, b, nb);
    fprintf(f, " %d\n", sqlite3StrICmp(a,b));
    fprintf(f, "nicmp "); hexOut(f, a, na); fputc(' ', f); hexOut(f, b, nb);
    fprintf(f, " %d %d\n", n, sqlite3_strnicmp(a,b,n));
    fprintf(f, "ihash "); hexOut(f, a, na); fprintf(f, " %d\n", sqlite3StrIHash(a));
  }
  fclose(f);
}

/* ---- UTF ---------------------------------------------------------------- */
static int translate8to16(const unsigned char *zIn, int n, unsigned char *zOut, int be){
  const unsigned char *zTerm = &zIn[n];
  unsigned char *z = zOut;
  unsigned int c;
  while( zIn<zTerm ){
    READ_UTF8(zIn, zTerm, c);
    if( be ){ WRITE_UTF16BE(z, c); }else{ WRITE_UTF16LE(z, c); }
  }
  return (int)(z - zOut);
}
static int translate16to8(const unsigned char *zIn, int n, unsigned char *zOut, int be){
  const unsigned char *zTerm = &zIn[n & ~1];
  unsigned char *z = zOut;
  unsigned int c;
  while( zIn<zTerm ){
    if( be ){ c = (*(zIn++))<<8; c += *(zIn++); }
    else    { c = *(zIn++); c += (*(zIn++))<<8; }
    if( c>=0xd800 && c<0xe000 ){
      if( zIn<zTerm ){
        int c2;
        if( be ){ c2 = ((*zIn++)<<8); c2 += (*zIn++); }
        else    { c2 = (*zIn++); c2 += ((*zIn++)<<8); }
        c = (c2&0x03FF) + ((c&0x003F)<<10) + (((c&0x03C0)+0x0040)<<10);
      }
    }
    WRITE_UTF8(z, c);
  }
  return (int)(z - zOut);
}

static void genUtf(const char *dir){
  FILE *f = openOut(dir, "utf.txt");
  int i, k;
  for(i=0; i<6000; i++){
    unsigned char in[40], out[200];
    int n = rndInt(24), m;
    for(k=0; k<n; k++){
      switch( rndInt(4) ){
        case 0: in[k] = (unsigned char)(0x20 + rndInt(0x5f)); break;
        case 1: in[k] = (unsigned char)(0x80 + rndInt(0x40)); break;
        case 2: in[k] = (unsigned char)(0xc0 + rndInt(0x40)); break;
        default: in[k] = (unsigned char)rnd(); break;
      }
    }
    fprintf(f, "u8 "); hexOut(f, in, n);
    m = translate8to16(in, n, out, 0); fputc(' ', f); hexOut(f, out, m);
    m = translate8to16(in, n, out, 1); fputc(' ', f); hexOut(f, out, m);
    in[n] = 0;
    fprintf(f, " %d", sqlite3Utf8CharLen((char*)in, -1));
    k = rndInt(n+1);
    fprintf(f, " %d %d", k, sqlite3Utf8CharLen((char*)in, k));
    {
      const unsigned char *z = in; u32 c = 0; int nc = 0;
      fputc(' ', f);
      while( *z && nc<40 ){ c = sqlite3Utf8Read(&z); fprintf(f, "%x,", c); nc++; }
      if( nc==0 ) fputc('-', f);
    }
    fputc('\n', f);

    /* UTF-16 input, with surrogates likely. */
    n = 2*rndInt(12);
    for(k=0; k<n; k++){
      in[k] = (k%2==1 && rndInt(3)==0) ? (unsigned char)(0xd8 + rndInt(8)) : (unsigned char)rnd();
    }
    fprintf(f, "u16 "); hexOut(f, in, n);
    m = translate16to8(in, n, out, 0); fputc(' ', f); hexOut(f, out, m);
    m = translate16to8(in, n, out, 1); fputc(' ', f); hexOut(f, out, m);
    k = rndInt(8);
    fprintf(f, " %d %d\n", k, n ? sqlite3Utf16ByteLen(in, n, k) : 0);
  }
  fclose(f);
}

/* ---- Tokenizer ---------------------------------------------------------- */
static const char *azSqlPiece[] = {
  "SELECT", "select", " ", "\n", "\t", "a", "t1", "_x", "\"quoted id\"", "\"un", "[br acket]",
  "[open", "`back`", "`open", "'str'", "'it''s'", "'open", "x'ABCD'", "X'abc'", "x'zz'",
  "x", "1", "1.5", ".5", "1e10", "1e", "1e+", "1.0e+", "0x1F", "0xg", "1_000", "1__0",
  "0x_1", "1.5_5", "12abc", "?", "?12", ":name", "@v", "$tcl", "$a::b", "$a(x y)", "$a(xy)",
  "#n", "$", ":", "--comment\n", "--eol", "/* c */", "/*open", "/", "*", "-", "->", "->>",
  "+", "%", "=", "==", "<", "<=", "<>", "<<", ">", ">=", ">>", "!", "!=", "|", "||", ",",
  "&", "~", ".", ";", "(", ")", "\xef\xbb\xbf", "\xef\xbb", "\xc3\xa9t\xc3\xa9", "\x01",
  "\\", "^", "{", "WINDOW", "OVER", "FILTER", "w", "AS", "sum(x)", "FROM", "WHERE",
  "CREATE", "TRIGGER", "temp", "TEMPORARY", "END", "explain", "BEGIN", "current_timestamp",
  "replace", "join", "LEFT", "rowid", "_rowid_", "\x7f", "INDEXED", "ISNULL", "NOTNULL",
};

static void randomSql(char *z, int nMax){
  int n = 1 + rndInt(14), i;
  z[0] = 0;
  for(i=0; i<n; i++){
    const char *p = azSqlPiece[rndInt(sizeof(azSqlPiece)/sizeof(azSqlPiece[0]))];
    if( (int)(strlen(z)+strlen(p)) < nMax-1 ) strcat(z, p);
  }
}

static const char *azFixedSql[] = {
  "SELECT 1.0e+", "SELECT 1.0E+", "SELECT 1.0e-", "SELECT 1.0E-", "SELECT 1.0e+/",
  "SELECT 1.0E+:", "SELECT 1.0e-:", "SELECT 1.0E-/", "SELECT 1.0F+5", "SELECT 1.0d-10",
  "SELECT 1.0e,5", "SELECT 1.0E.10", "SELECT 1, 2 /*", "SELECT 1, 2 /* ",
  "SELECT sum(x) OVER (ORDER BY y) FROM t", "SELECT sum(x) OVER w FROM t WINDOW w AS (ORDER BY y)",
  "SELECT count(*) FILTER (WHERE x) FROM t", "SELECT filter FROM t", "SELECT over, window FROM t",
  "SELECT x FROM window", "CREATE TABLE over(window, filter)", "", ";", ";;", "   ",
  "-- only a comment", "SELECT 1; SELECT 2", "SELECT 1;", NULL
};

/* Mirror of the token loop in sqlite3RunParser(). */
static void parserStream(FILE *f, const char *zSql){
  int lastTokenParsed = -1;
  i64 n;
  int tokenType;
  const char *zStart = zSql;
  while( 1 ){
    n = sqlite3GetToken((u8*)zSql, &tokenType);
    if( tokenType>=TK_WINDOW ){
      if( tokenType==TK_SPACE ){ zSql += n; continue; }
      if( zSql[0]==0 ){
        if( lastTokenParsed==TK_SEMI ){
          tokenType = 0;
        }else if( lastTokenParsed==0 ){
          break;
        }else{
          tokenType = TK_SEMI;
        }
        n = 0;
      }else if( tokenType==TK_WINDOW ){
        tokenType = analyzeWindowKeyword((const u8*)&zSql[6]);
      }else if( tokenType==TK_OVER ){
        tokenType = analyzeOverKeyword((const u8*)&zSql[4], lastTokenParsed);
      }else if( tokenType==TK_FILTER ){
        tokenType = analyzeFilterKeyword((const u8*)&zSql[6], lastTokenParsed);
      }else if( tokenType==TK_COMMENT ){
        zSql += n;
        continue;
      }else if( tokenType!=TK_QNUMBER ){
        fprintf(f, "E%d:%d", (int)(zSql-zStart), (int)n);
        return;
      }
    }
    fprintf(f, "%d:%d,", tokenType, (int)n);
    lastTokenParsed = tokenType;
    zSql += n;
  }
}

static void genTokens(const char *dir){
  FILE *f = openOut(dir, "tokens.txt");
  FILE *g = openOut(dir, "complete.txt");
  char z[600];
  int i;
  for(i=0; i<8000; i++){
    const char *zSql;
    if( i < (int)(sizeof(azFixedSql)/sizeof(azFixedSql[0]))-1 ){
      zSql = azFixedSql[i];
    }else{
      randomSql(z, sizeof(z));
      zSql = z;
    }
    /* Raw tokens */
    hexOut(f, zSql, (int)strlen(zSql));
    fputc(' ', f);
    {
      const char *p = zSql; int t; i64 n; int any = 0;
      while( (n = sqlite3GetToken((u8*)p, &t))>0 ){
        fprintf(f, "%d:%d,", t, (int)n); p += n; any = 1;
      }
      if( !any ) fputc('-', f);
    }
    fputc(' ', f);
    parserStream(f, zSql);
    fputc('\n', f);

    hexOut(g, zSql, (int)strlen(zSql));
    fprintf(g, " %lld\n", (long long)sqlite3_incomplete(zSql));
  }
  fclose(f);
  fclose(g);
}

/* ---- PRNG and Bitvec ---------------------------------------------------- */
static void genRandom(const char *dir){
  FILE *f = openOut(dir, "random.txt");
  static const int aN[] = {1, 4, 7, 64, 100, 3, 200, 65, 1, 1, 0, 16, 33};
  unsigned char buf[256];
  int i;
  for(i=0; i<(int)(sizeof(aN)/sizeof(aN[0])); i++){
    if( aN[i]==0 ){
      sqlite3_randomness(0, 0);   /* reset: reseeds with the same bytes */
      fprintf(f, "0 -\n");
      continue;
    }
    sqlite3_randomness(aN[i], buf);
    fprintf(f, "%d ", aN[i]); hexOut(f, buf, aN[i]); fputc('\n', f);
  }
  fclose(f);
}

static void genBitvec(const char *dir){
  FILE *f = openOut(dir, "bitvec.txt");
  static const char *azProg[] = {
    "400|5 1 1 1 0", "400|5 1 234 1 0", "400|1 400 1 1 0", "4000|1 4000 1 1 0",
    "40000|1 40000 1 1 0", "400000|1 400000 1 1 0", "400|1 400 1 7 0", "4000|1 4000 1 7 0",
    "40000|1 40000 1 7 0", "400000|1 400000 1 7 0", "400|1 400 1 1 2 400 1 1 0",
    "4000|1 4000 1 1 2 4000 1 1 0", "40000|1 40000 1 1 2 40000 1 1 0",
    "400000|1 400000 1 1 2 400000 1 1 0", "400|1 400 1 1 2 400 1 7 0",
    "4000|1 4000 1 1 2 4000 1 7 0", "40000|1 40000 1 1 2 40000 1 77 0",
    "400000|1 400000 1 1 2 400000 1 777 0", "400000|1 5000 100000 1 2 400000 1 37 0",
    "5000|1 25 121 125 1 50 121 125 2 25 121 125 0", "4000|3 2000 4 2000 0",
    "4000|3 10 2 4000 1 1 0", "5000|3 20 2 5000 1 1 0", "50000|3 60 2 50000 1 1 0",
    "-100|1 150 1 1 0", NULL
  };
  int k;
  for(k=0; azProg[k]; k++){
    int aOp[64], n = 0, sz;
    const char *p = azProg[k];
    sz = atoi(p);
    p = strchr(p, '|') + 1;
    while( *p ){
      aOp[n++] = (int)strtol(p, (char**)&p, 10);
      while( *p==' ' ) p++;
    }
    fprintf(f, "%s|%d\n", azProg[k], sqlite3BitvecBuiltinTest(sz, aOp));
  }
  fclose(f);
}

/* ---- printf ------------------------------------------------------------- */
static const char *azPfStr[] = {
  "", "a", "hello", "it's", "say \"hi\"", "tab\there", "nl\nx", "back\\slash",
  "caf\xc3\xa9", "\xe6\xbc\xa2\xe5\xad\x97\xf0\x9f\x8e\x89", "ctl\x01\x1f\x7f", "x'y''z",
  "a fairly long string that goes past the seventy byte stack buffer used by printf",
  "\xc3", "\x80\x80", 0
};
static const int nPfStr = sizeof(azPfStr)/sizeof(azPfStr[0]);

/* Format with one argument list in three modes and record the results. */
static void pfOut(FILE *f, const char *zMode, const char *fmt, const char *zArgs,
                  const char *zRes, int nRes, int rc){
  fprintf(f, "%s ", zMode); hexOut(f, fmt, (int)strlen(fmt));
  fprintf(f, " %s %d ", zArgs, rc);
  if( zRes==0 ){
    fputc('~', f);
  }else if( nRes>200 ){
    /* Long results: length and 64-bit FNV-1a hash */
    u64 h = 0xcbf29ce484222325ULL; int k;
    for(k=0; k<nRes; k++){ h ^= (unsigned char)zRes[k]; h *= 0x100000001b3ULL; }
    fprintf(f, "#%d:%016llx", nRes, (unsigned long long)h);
  }else{
    hexOut(f, zRes, nRes);
  }
  fputc('\n', f);
}
static FILE *pfFile;
static const char *pfArgs;
static void pfAll(const char *fmt, ...){
  static const int aSnp[] = {1, 2, 5, 10, 20, 50, 80};
  static const int aMx[] = {10, 30, 100};
  va_list ap, ap2;
  char zMode[32];
  va_start(ap, fmt);
  /* sqlite3_mprintf */
  {
    StrAccum acc; char zBase[70];
    va_copy(ap2, ap);
    sqlite3StrAccumInit(&acc, 0, zBase, sizeof(zBase), SQLITE_MAX_LENGTH);
    sqlite3_str_vappendf(&acc, fmt, ap2);
    va_end(ap2);
    {
      int n = acc.nChar; int rc = acc.accError;
      char *z = sqlite3StrAccumFinish(&acc);
      pfOut(pfFile, "M", fmt, pfArgs, z, n, rc);
      if( z && z!=zBase ) hFree(z);
    }
  }
  /* sqlite3_snprintf with a small buffer */
  {
    char zBuf[100];
    int n = aSnp[rndInt(sizeof(aSnp)/sizeof(aSnp[0]))];
    StrAccum acc;
    va_copy(ap2, ap);
    sqlite3StrAccumInit(&acc, 0, zBuf, n, 0);
    sqlite3_str_vappendf(&acc, fmt, ap2);
    va_end(ap2);
    zBuf[acc.nChar] = 0;
    snprintf(zMode, sizeof(zMode), "S%d", n);
    pfOut(pfFile, zMode, fmt, pfArgs, zBuf, acc.nChar, acc.accError);
  }
  /* sqlite3_str_new-style accumulator with a small limit */
  {
    StrAccum acc;
    int mx = aMx[rndInt(sizeof(aMx)/sizeof(aMx[0]))];
    va_copy(ap2, ap);
    sqlite3StrAccumInit(&acc, 0, 0, 0, mx);
    sqlite3_str_vappendf(&acc, fmt, ap2);
    va_end(ap2);
    {
      int n = acc.nChar; int rc = acc.accError;
      char *z = sqlite3StrAccumFinish(&acc);
      snprintf(zMode, sizeof(zMode), "A%d", mx);
      pfOut(pfFile, zMode, fmt, pfArgs, z, n, rc);
      hFree(z);
    }
  }
  va_end(ap);
}

static void hexArg(char *z, const char *s){
  if( s==0 ){ strcpy(z, "~"); return; }
  if( *s==0 ){ strcpy(z, "-"); return; }
  for(; *s; s++, z+=2) sprintf(z, "%02x", (unsigned char)*s);
}

static void genPrintf(const char *dir){
  static const char zConv[] = "diuxXocsqQwjJfeEgGrp%k";
  /* Extreme '*' values: INT_MIN and -INT_MAX hit the clamping code; the
  ** others exceed the small buffers and limits.  (Billions would make C
  ** allocate and fill gigabytes.) */
  static const int aBigStar[] = {(int)0x80000000, -2147483647, 5000, 100000, -100000};
  static const char *azLit[] = {"", "", "", "x", "<", "abc ", " ;", "\xc3\xa9"};
  FILE *f = openOut(dir, "printf.txt");
  int i;
  pfFile = f;
  for(i=0; i<12000; i++){
    char fmt[200], zArgs[600], zStar[64];
    char conv = zConv[rndInt(sizeof(zConv)-1)];
    int nStar = 0, aStar[2] = {0,0};
    int lng = 0;
    char *p = fmt;
    int k;
    zStar[0] = 0;
    p += sprintf(p, "%s%%", azLit[rndInt(8)]);
    for(k=0; k<3; k++){ if( rndInt(3)==0 ) *p++ = "-+ #!0,"[rndInt(7)]; }
    switch( rndInt(5) ){
      case 0: break;
      case 1: case 2: p += sprintf(p, "%d", 1+rndInt(30)); break;
      case 3: *p++ = '*'; aStar[nStar++] = rndInt(5)==0 ? aBigStar[rndInt(5)] : rndInt(60)-20; break;
      default: p += sprintf(p, "%d", rndInt(4)==0 ? 100+rndInt(200) : rndInt(10)); break;
    }
    switch( rndInt(5) ){
      case 0: case 1: break;
      case 2: p += sprintf(p, ".%d", rndInt(25)); break;
      case 3: *p++ = '.'; *p++ = '*'; aStar[nStar++] = rndInt(5)==0 ? aBigStar[rndInt(5)] : rndInt(40)-10; break;
      default: p += sprintf(p, ".%d", rndInt(3)==0 ? 30+rndInt(100) : rndInt(6)); break;
    }
    if( strchr("diuxXor", conv) ){
      lng = rndInt(3);
      if( lng==1 ) *p++ = 'l';
      if( lng==2 ){ *p++ = 'l'; *p++ = 'l'; }
    }
    *p++ = conv;
    p += sprintf(p, "%s", azLit[rndInt(8)]);
    *p = 0;
    if( nStar==1 ) sprintf(zStar, "i:%d,", aStar[0]);
    if( nStar==2 ) sprintf(zStar, "i:%d,i:%d,", aStar[0], aStar[1]);
#define PF(...) do{ if(nStar==0) pfAll(fmt, __VA_ARGS__); \
                    else if(nStar==1) pfAll(fmt, aStar[0], __VA_ARGS__); \
                    else pfAll(fmt, aStar[0], aStar[1], __VA_ARGS__); }while(0)
    pfArgs = zArgs;
    if( getenv("GOLDEN_TRACE") ){ fprintf(stderr, "case %d: %s\n", i, fmt); }
    switch( conv ){
      case 'd': case 'i': case 'r': {
        i64 v = (i64)rnd() >> rndInt(64);
        if( rndInt(8)==0 ) v = rndInt(2) ? LARGEST_INT64 : SMALLEST_INT64;
        if( lng==0 ){
          int x = (int)v;
          sprintf(zArgs, "%si:%d", zStar, x);
          PF(x);
        }else{
          sprintf(zArgs, "%sL:%lld", zStar, (long long)v);
          PF((long long)v);
        }
        break;
      }
      case 'u': case 'x': case 'X': case 'o': {
        u64 v = rnd() >> rndInt(64);
        if( lng==0 ){
          unsigned x = (unsigned)v;
          sprintf(zArgs, "%su:%u", zStar, x);
          PF(x);
        }else{
          sprintf(zArgs, "%sU:%llu", zStar, (unsigned long long)v);
          PF((unsigned long long)v);
        }
        break;
      }
      case 'p': {
        u64 v = rnd() >> rndInt(64);
        sprintf(zArgs, "%sp:%llx", zStar, (unsigned long long)v);
        PF((void*)(uintptr_t)v);
        break;
      }
      case 'c': {
        unsigned x;
        switch( rndInt(4) ){
          case 0: x = 0x20 + rndInt(0x5f); break;
          case 1: x = 0x80 + rndInt(0x780); break;
          case 2: x = rndInt(0x110000); break;
          default: x = (unsigned)rnd() & 0x1fffff; break;
        }
        if( x==0 ) x = 'z';
        sprintf(zArgs, "%su:%u", zStar, x);
        PF(x);
        break;
      }
      case 's': case 'q': case 'Q': case 'w': case 'j': case 'J': {
        const char *z = azPfStr[rndInt(nPfStr)];
        char h[400];
        hexArg(h, z);
        sprintf(zArgs, "%ss:%s", zStar, h);
        PF(z);
        break;
      }
      case 'f': case 'e': case 'E': case 'g': case 'G': {
        double d;
        u64 b;
        switch( rndInt(12) ){
          case 0: d = INFINITY; break;
          case 1: d = -INFINITY; break;
          case 2: d = NAN; break;
          case 3: d = -0.0; break;
          case 4: d = 0.0; break;
          case 5: d = (rndInt(2000)-1000)/8.0; break;
          default: d = randomDouble(); break;
        }
        memcpy(&b, &d, 8);
        sprintf(zArgs, "%sd:%016llx", zStar, (unsigned long long)b);
        PF(d);
        break;
      }
      default: {
        /* %% and invalid conversions take no argument */
        if( nStar==0 ){ strcpy(zArgs, "-"); pfAll(fmt, 0); }
        else{ strcpy(zArgs, zStar); zArgs[strlen(zArgs)-1] = 0; PF(0); }
        break;
      }
    }
#undef PF
  }
  /* Hand-written formats with several conversions. */
  {
    static const struct { const char *fmt; } aFix[] = {{0}};
    (void)aFix;
    pfArgs = "s:6869,i:5,d:400921fb54442d18";
    pfAll("name=%s n=%5d pi=%.3f%%", "hi", 5, 3.14159265358979);
    pfArgs = "s:69742773,s:~,s:69742773";
    pfAll("INSERT INTO t VALUES(%Q,%Q,'%q');", "it's", (char*)0, "it's");
    pfArgs = "i:1,i:2,i:3,i:11,i:12,i:13,i:21,i:101,i:111";
    pfAll("%r %r %r %r %r %r %r %r %r", 1, 2, 3, 11, 12, 13, 21, 101, 111);
    pfArgs = "-";
    pfAll("trailing %");
    pfAll("%");
    pfAll("%5");
    pfAll("%-");
    pfAll("before %y after");
  }
  fclose(f);
}

/* ---- hash.c ------------------------------------------------------------ */
static void genHash(const char *dir){
  /* Each scenario: a sequence of inserts and removes on a Hash, then the
  ** keys in iteration order.  Keys differ in case between operations. */
  FILE *f = openOut(dir, "hash.txt");
  int sc;
  for(sc=0; sc<400; sc++){
    Hash h;
    int nOp = 1 + rndInt(sc<200 ? 30 : 400), k;
    char *azKey[400];
    sqlite3HashInit(&h);
    fprintf(f, "ops ");
    for(k=0; k<nOp; k++){
      char z[16];
      int id = rndInt(sc<200 ? 20 : 300);
      int j;
      snprintf(z, sizeof(z), "Key%d", id);
      for(j=0; z[j]; j++) if( rndInt(2) ) z[j] ^= (z[j]>='A' && z[j]<='z' && z[j]!='_') ? 0x20 : 0;
      azKey[k] = strdup(z);
      if( rndInt(4)==0 ){
        sqlite3HashInsert(&h, azKey[k], 0);
        fprintf(f, "-%s,", z);
      }else{
        sqlite3HashInsert(&h, azKey[k], (void*)(intptr_t)(k+1));
        fprintf(f, "+%s,", z);
      }
    }
    fprintf(f, " order ");
    {
      HashElem *e;
      int any = 0;
      for(e=sqliteHashFirst(&h); e; e=sqliteHashNext(e)){
        fprintf(f, "%s=%d,", e->pKey, (int)(intptr_t)sqliteHashData(e));
        any = 1;
      }
      if( !any ) fputc('-', f);
    }
    fputc('\n', f);
    sqlite3HashClear(&h);
    for(k=0; k<nOp; k++) free(azKey[k]);
  }
  fclose(f);
}

int main(int argc, char **argv){
  const char *dir = argc>1 ? argv[1] : ".";
  genAtof(dir);
  genAtoi(dir);
  genFpDecode(dir);
  genVarint(dir);
  genLogEst(dir);
  genStrings(dir);
  genUtf(dir);
  genTokens(dir);
  genRandom(dir);
  genBitvec(dir);
  genPrintf(dir);
  genHash(dir);
  return 0;
}
