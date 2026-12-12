/* Reference output for crates/sqlite3/tests/api_fts5.rs: build with the
** amalgamation and FTS5
**   gcc -DSQLITE_ENABLE_FTS5 -I<amal> api_fts5.c <amal>/sqlite3.c -lm
** and run from crates/sqlite3/tests/data/fts5; its output is
** tests/data/api_fts5.expected.
**
** Runs the SQL scripts in that folder (one statement a line), then tests
** an auxiliary function that calls each function of the extension API,
** and a tokenizer that adds synonyms. */
#include "sqlite3.h"
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include <ctype.h>

static int cb(void*p,int n,char**v,char**c){for(int i=0;i<n;i++)printf("%s%s",i?"|":"",v[i]?v[i]:"NULL");printf("\n");return 0;}
static void run(sqlite3*db,const char*s){char*e=0;printf("> %s\n",s);int rc=sqlite3_exec(db,s,cb,0,&e);if(rc)printf("ERR %d %s\n",sqlite3_extended_errcode(db),e);sqlite3_free(e);}

static void script(const char*name){
  sqlite3*db;sqlite3_open(":memory:",&db);
  printf("## %s\n",name);
  FILE*f=fopen(name,"r");char line[100000];
  while(fgets(line,sizeof line,f)){size_t n=strlen(line);while(n&&(line[n-1]=='\n'||line[n-1]==';'))line[--n]=0;if(!n)continue;run(db,line);}
  fclose(f);sqlite3_close(db);
}

static fts5_api *fts5api(sqlite3*db){
  fts5_api*p=0;sqlite3_stmt*s=0;
  sqlite3_prepare_v2(db,"SELECT fts5(?1)",-1,&s,0);
  sqlite3_bind_pointer(s,1,(void*)&p,"fts5_api_ptr",0);
  sqlite3_step(s);sqlite3_finalize(s);
  return p;
}

/* probe(t): a description of the row from every API function. */
static int countCb(const Fts5ExtensionApi*a,Fts5Context*c,void*p){(*(int*)p)++;return SQLITE_OK;}
static int tokCb(void*p,int f,const char*t,int n,int s,int e){(*(int*)p)++;return SQLITE_OK;}
static void probe(const Fts5ExtensionApi*api,Fts5Context*ctx,sqlite3_context*pc,int nVal,sqlite3_value**ap){
  char buf[8000];int n=0;
#define P(...) n += snprintf(buf+n, sizeof(buf)-n, __VA_ARGS__)
  sqlite3_int64 nRow=0,nTok=0;int rc;
  rc=api->xRowCount(ctx,&nRow);if(rc)P("E%d",rc);
  rc=api->xColumnTotalSize(ctx,-1,&nTok);if(rc)P("E%d",rc);
  P("r%lld c%d rows%lld tok%lld",api->xRowid(ctx),api->xColumnCount(ctx),nRow,nTok);
  int np=api->xPhraseCount(ctx);
  for(int i=0;i<np;i++){
    int sz=api->xPhraseSize(ctx,i);P(" p%d:%d",i,sz);
    for(int t=0;t<sz;t++){const char*z=0;int nz=0;rc=api->xQueryToken(ctx,i,t,&z,&nz);if(rc)P("E%d",rc);else P("=%.*s",nz,z);}
    int hits=0;rc=api->xQueryPhrase(ctx,i,&hits,countCb);if(rc)P("E%d",rc);P(" hits%d",hits);
    Fts5PhraseIter it;int c,o;
    rc=api->xPhraseFirst(ctx,i,&it,&c,&o);if(rc)P("E%d",rc);
    else for(;c>=0;api->xPhraseNext(ctx,&it,&c,&o))P(" (%d,%d)",c,o);
    rc=api->xPhraseFirstColumn(ctx,i,&it,&c);if(rc)P("E%d",rc);
    else for(;c>=0;api->xPhraseNextColumn(ctx,&it,&c))P(" [%d]",c);
  }
  int ni=0;rc=api->xInstCount(ctx,&ni);if(rc)P("E%d",rc);P(" inst%d",ni);
  for(int k=0;k<ni;k++){int ip,ic,io;rc=api->xInst(ctx,k,&ip,&ic,&io);if(rc){P("E%d",rc);continue;}P(" %d/%d/%d",ip,ic,io);
    const char*z=0;int nz=0;rc=api->xInstToken(ctx,k,0,&z,&nz);if(rc)P("E%d",rc);else P(":%.*s",nz,z?z:"");}
  int ip,ic,io;rc=api->xInst(ctx,ni,&ip,&ic,&io);P(" past%d",rc);
  for(int i=0;i<api->xColumnCount(ctx);i++){int s=0;rc=api->xColumnSize(ctx,i,&s);if(rc)P("E%d",rc);P(" sz%d",s);
    const char*z=0;int nz=0;rc=api->xColumnText(ctx,i,&z,&nz);if(rc)P("E%d",rc);else if(z)P(" '%.*s'",nz,z);else P(" null");
    if(z){int nt=0;rc=api->xTokenize(ctx,z,nz,&nt,tokCb);P(" ntok%d",nt);}}
  int s=0;rc=api->xColumnSize(ctx,-1,&s);P(" all%d",s);
  rc=api->xColumnSize(ctx,99,&s);P(" bad%d",rc);
  int*pn=api->xGetAuxdata(ctx,0);if(!pn){pn=malloc(sizeof(int));*pn=0;api->xSetAuxdata(ctx,pn,free);}
  (*pn)++;P(" call%d",*pn);
  for(int i=0;i<nVal;i++)P(" arg%s",sqlite3_value_text(ap[i])?(const char*)sqlite3_value_text(ap[i]):"NULL");
  sqlite3_result_text(pc,buf,-1,SQLITE_TRANSIENT);
}

/* The "syn" tokenizer: lower-case ASCII words; "colour" also gives
** "color", and in queries "big" also gives "large"; with the argument
** "upper", tokens are upper case instead. */
typedef struct { int upper; } Syn;
static int synCreate(void*p,const char**az,int n,Fts5Tokenizer**pp){
  for(int i=0;i<n;i++) if(strcmp(az[i],"upper")!=0) return SQLITE_ERROR;
  Syn*s=malloc(sizeof(Syn));s->upper=n>0;*pp=(Fts5Tokenizer*)s;return SQLITE_OK;}
static void synDelete(Fts5Tokenizer*p){free(p);}
static int synTokenize(Fts5Tokenizer*pTok,void*ctx,int flags,const char*z,int nz,const char*loc,int nloc,
    int(*x)(void*,int,const char*,int,int,int)){
  Syn*s=(Syn*)pTok;int i=0;
  while(i<nz){
    while(i<nz && !isalnum((unsigned char)z[i])) i++;
    int st=i;char w[256];int nw=0;
    while(i<nz && isalnum((unsigned char)z[i])){ if(nw<255) w[nw++]=s->upper?toupper(z[i]):tolower(z[i]); i++; }
    if(nw==0) break;
    int rc=x(ctx,0,w,nw,st,i);if(rc) return rc;
    if(nw==6 && memcmp(w,"colour",6)==0){rc=x(ctx,FTS5_TOKEN_COLOCATED,"color",5,st,i);if(rc)return rc;}
    if((flags&FTS5_TOKENIZE_QUERY) && nw==3 && memcmp(w,"big",3)==0){rc=x(ctx,FTS5_TOKEN_COLOCATED,"large",5,st,i);if(rc)return rc;}
  }
  return SQLITE_OK;
}

int main(void){
  script("basic.sql");
  script("opts.sql");
  script("big.sql");
  script("tok.sql");
  script("q.sql");
  script("loc.sql");
  script("stress.sql");
  printf("## api\n");
  sqlite3*db;sqlite3_open(":memory:",&db);
  fts5_api*api=fts5api(db);
  printf("probe %d\n",api->xCreateFunction(api,"probe",0,probe,0));
  fts5_tokenizer_v2 tok={2,synCreate,synDelete,synTokenize};
  printf("syn %d\n",api->xCreateTokenizer_v2(api,"syn",0,&tok,0));
  const char*detail[]={"full","columns","none"};
  for(int d=0;d<3;d++){
    char sql[400];
    sqlite3_snprintf(sizeof sql,sql,"CREATE VIRTUAL TABLE t%d USING fts5(a, b, tokenize=syn, detail=%s)",d,detail[d]);run(db,sql);
    sqlite3_snprintf(sizeof sql,sql,"INSERT INTO t%d VALUES('The colour of the big sea', 'a large boat'), ('Green colour', 'big big ship'), ('nothing here', 'at all')",d);run(db,sql);
    sqlite3_snprintf(sizeof sql,sql,"SELECT rowid, probe(t%d, 'x', 2) FROM t%d WHERE t%d MATCH 'color OR big'",d,d,d);run(db,sql);
    sqlite3_snprintf(sizeof sql,sql,"SELECT rowid, probe(t%d) FROM t%d WHERE t%d MATCH 'colour' ORDER BY rank",d,d,d);run(db,sql);
    sqlite3_snprintf(sizeof sql,sql,"SELECT rowid, probe(t%d) FROM t%d WHERE t%d MATCH 'b:big' ORDER BY rowid DESC",d,d,d);run(db,sql);
    sqlite3_snprintf(sizeof sql,sql,"SELECT rowid, probe(t%d) FROM t%d WHERE t%d MATCH 'gr*'",d,d,d);run(db,sql);
    sqlite3_snprintf(sizeof sql,sql,"SELECT rowid, highlight(t%d, 0, '[', ']'), highlight(t%d, 1, '[', ']') FROM t%d WHERE t%d MATCH 'big'",d,d,d,d);run(db,sql);
    sqlite3_snprintf(sizeof sql,sql,"SELECT rowid, bm25(t%d) FROM t%d WHERE t%d MATCH 'colour' ORDER BY rank",d,d,d);run(db,sql);
  }
  run(db,"SELECT rowid, probe(t0) FROM t0 WHERE t0 MATCH '\"colour of\"'");
  run(db,"SELECT rowid, probe(t0) FROM t0 WHERE t0 MATCH 'NEAR(sea boat, 5)'");
  run(db,"SELECT probe(t0) FROM t0");
  run(db,"SELECT probe(1)");
  run(db,"SELECT probe(t0) FROM t0 WHERE t0 MATCH '*id'");
  run(db,"CREATE VIRTUAL TABLE u USING fts5(a, tokenize='syn upper')");
  run(db,"INSERT INTO u VALUES('Hello big World')");
  run(db,"SELECT rowid, probe(u) FROM u WHERE u MATCH 'HELLO'");
  run(db,"SELECT rowid FROM u WHERE u MATCH 'hello'");
  run(db,"CREATE VIRTUAL TABLE v USING fts5(a, tokenize='syn bad')");
  run(db,"CREATE VIRTUAL TABLE w USING fts5(a, b UNINDEXED, content='', contentless_delete=1, tokenize=syn)");
  run(db,"INSERT INTO w(rowid, a, b) VALUES(7, 'colour me big', 'u')");
  run(db,"SELECT rowid, probe(w) FROM w WHERE w MATCH 'color'");
  sqlite3_close(db);
  return 0;
}
