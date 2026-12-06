/* Print every SQL keyword and its token, in sqlite3_keyword_name() order.
** Compiled against the keywordhash.h and parse.h generated from the SQLite
** sources by tools/codegen/run.sh. */
#include <stdio.h>
#include <assert.h>
#include <string.h>
#define SQLITE_OK 0
#define SQLITE_ERROR 1
typedef unsigned char u8; typedef long long i64;
#define testcase(X)
#define SQLITE_ASCII 1
#include "parse.h"
static const unsigned char UpperToLower[256]={
#define X(i) ((i)>='A'&&(i)<='Z'?(i)+32:(i))
#include "u2l.inc"
};
#define charMap(X) UpperToLower[(unsigned char)X]
#define sqlite3_keyword_name kwn
#define sqlite3_keyword_count kwc
#define sqlite3_keyword_check kwk
#define SQLITE_N_KEYWORD SNK
#include "keywordhash.h"
static const char *tkname(int t){
  static char b[64];
  #include "tknames.inc"
  sprintf(b,"%d",t); return b;
}
int main(){
  int i,n=kwc();
  for(i=0;i<n;i++){ const char *z; int len,t=60; kwn(i,&z,&len);
    char buf[64]; memcpy(buf,z,len); buf[len]=0;
    keywordCode(buf,len,&t); printf("%s %s\n",buf,tkname(t)); }
}
