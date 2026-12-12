/* Reference output for crates/sqlite3/tests/api_vtab.rs: build with the
** amalgamation (gcc -I<amal> api_vtab.c <amal>/sqlite3.c -lm) and run in
** /tmp/vt; its output is tests/data/api_vtab.expected.
**
** Two modules that log what the library asks of them: "tab", a table of
** ten fixed rows made with CREATE VIRTUAL TABLE, and "seq", an
** eponymous-only table-valued function. */
#include "sqlite3.h"
#include <stdio.h>
#include <string.h>
#include <stdlib.h>

static int cb(void*p,int n,char**v,char**c){for(int i=0;i<n;i++)printf("%s%s",i?"|":"",v[i]?v[i]:"NULL");printf("\n");return 0;}
static void run(sqlite3*db,const char*s){char*e=0;printf("> %s\n",s);int rc=sqlite3_exec(db,s,cb,0,&e);if(rc)printf("ERR %d %s\n",sqlite3_extended_errcode(db),e);sqlite3_free(e);}

/* ---- tab ---- */
typedef struct { sqlite3_vtab base; } TabVtab;
typedef struct { sqlite3_vtab_cursor base; int i, last, idx, b, gt, lim, n; } TabCur;
static int tabNew(sqlite3*db,void*aux,int argc,const char*const*argv,sqlite3_vtab**pp,char**err,const char*what){
  printf("%s", what);for(int i=0;i<argc;i++)printf(" %s",argv[i]);printf("\n");
  if(argc>3 && strcmp(argv[3],"fail")==0){*err=sqlite3_mprintf("tab: told to fail");return SQLITE_ERROR;}
  if(argc>3 && strcmp(argv[3],"nodecl")==0){*pp=sqlite3_malloc(sizeof(TabVtab));memset(*pp,0,sizeof(TabVtab));return SQLITE_OK;}
  int rc=sqlite3_declare_vtab(db,"CREATE TABLE x(a INTEGER, b INTEGER, c TEXT)");
  if(rc) return rc;
  *pp=sqlite3_malloc(sizeof(TabVtab));memset(*pp,0,sizeof(TabVtab));return SQLITE_OK;}
static int tabCreate(sqlite3*db,void*aux,int argc,const char*const*argv,sqlite3_vtab**pp,char**err){return tabNew(db,aux,argc,argv,pp,err,"create");}
static int tabConnect(sqlite3*db,void*aux,int argc,const char*const*argv,sqlite3_vtab**pp,char**err){return tabNew(db,aux,argc,argv,pp,err,"connect");}
static int tabDisconnect(sqlite3_vtab*p){sqlite3_free(p);return SQLITE_OK;}
static int tabDestroy(sqlite3_vtab*p){printf("destroy\n");sqlite3_free(p);return SQLITE_OK;}
static int tabBest(sqlite3_vtab*tab,sqlite3_index_info*p){
  int argv=0,idx=0;
  printf("BI");
  for(int i=0;i<p->nConstraint;i++)printf(" %d:%d%s",p->aConstraint[i].iColumn,p->aConstraint[i].op,p->aConstraint[i].usable?"u":"");
  for(int i=0;i<p->nOrderBy;i++)printf(" ob%d%s",p->aOrderBy[i].iColumn,p->aOrderBy[i].desc?"d":"a");
  printf(" d%d\n",sqlite3_vtab_distinct(p));
  for(int i=0;i<p->nConstraint;i++){if(p->aConstraint[i].usable&&p->aConstraint[i].op==SQLITE_INDEX_CONSTRAINT_EQ&&p->aConstraint[i].iColumn==0&&!(idx&1)){p->aConstraintUsage[i].argvIndex=++argv;p->aConstraintUsage[i].omit=1;idx|=1;}}
  for(int i=0;i<p->nConstraint;i++){if(p->aConstraint[i].usable&&p->aConstraint[i].op==SQLITE_INDEX_CONSTRAINT_EQ&&p->aConstraint[i].iColumn==1&&!(idx&2)){p->aConstraintUsage[i].argvIndex=++argv;idx|=2;}}
  for(int i=0;i<p->nConstraint;i++){if(p->aConstraint[i].usable&&p->aConstraint[i].op==SQLITE_INDEX_CONSTRAINT_GT&&p->aConstraint[i].iColumn==0&&!(idx&8)){p->aConstraintUsage[i].argvIndex=++argv;p->aConstraintUsage[i].omit=1;idx|=8;}}
  for(int i=0;i<p->nConstraint;i++){if(p->aConstraint[i].usable&&p->aConstraint[i].op==SQLITE_INDEX_CONSTRAINT_LIMIT&&!(idx&4)){p->aConstraintUsage[i].argvIndex=++argv;idx|=4;}}
  if(idx&1){p->estimatedCost=1;p->estimatedRows=1;p->idxFlags=SQLITE_INDEX_SCAN_UNIQUE;}
  else if(idx&2){p->estimatedCost=10;p->estimatedRows=2;}
  else if(idx&8){p->estimatedCost=50;p->estimatedRows=5;}
  else {p->estimatedCost=100;p->estimatedRows=10;}
  if(p->nOrderBy==1&&p->aOrderBy[0].iColumn==0&&!p->aOrderBy[0].desc)p->orderByConsumed=1;
  p->idxNum=idx;p->idxStr=sqlite3_mprintf("i%d",idx);p->needToFreeIdxStr=1;
  return SQLITE_OK;}
static int tabOpen(sqlite3_vtab*p,sqlite3_vtab_cursor**pp){TabCur*c=sqlite3_malloc(sizeof(TabCur));memset(c,0,sizeof(*c));*pp=&c->base;return SQLITE_OK;}
static int tabClose(sqlite3_vtab_cursor*c){sqlite3_free(c);return SQLITE_OK;}
static int tabB(int i){return (i*7)%5;}
static int tabMatch(TabCur*c){if(c->idx&2 && tabB(c->i)!=c->b)return 0;if(c->idx&8 && c->i<=c->gt)return 0;return 1;}
static void tabSkip(TabCur*c){while(c->i<=c->last && !tabMatch(c))c->i++;}
static int tabFilter(sqlite3_vtab_cursor*cur,int idx,const char*s,int argc,sqlite3_value**argv){
  TabCur*c=(TabCur*)cur;int k=0;
  printf("F %d %s",idx,s?s:"-");for(int i=0;i<argc;i++)printf(" %s",sqlite3_value_text(argv[i])?(const char*)sqlite3_value_text(argv[i]):"NULL");printf("\n");
  c->idx=idx;c->i=1;c->last=10;c->n=0;c->lim=-1;
  if(idx&1){int a=sqlite3_value_int(argv[k++]);c->i=a;c->last=a;if(a<1||a>10){c->i=11;}}
  if(idx&2){c->b=sqlite3_value_int(argv[k++]);}
  if(idx&8){c->gt=sqlite3_value_int(argv[k++]);}
  if(idx&4){c->lim=sqlite3_value_int(argv[k++]);}
  tabSkip(c);if(c->lim==0)c->i=11;return SQLITE_OK;}
static int tabNext(sqlite3_vtab_cursor*cur){TabCur*c=(TabCur*)cur;c->i++;c->n++;tabSkip(c);if(c->lim>=0&&c->n>=c->lim)c->i=11;return SQLITE_OK;}
static int tabEof(sqlite3_vtab_cursor*cur){TabCur*c=(TabCur*)cur;return c->i>c->last;}
static int tabColumn(sqlite3_vtab_cursor*cur,sqlite3_context*ctx,int i){TabCur*c=(TabCur*)cur;
  if(i==0)sqlite3_result_int(ctx,c->i);else if(i==1)sqlite3_result_int(ctx,tabB(c->i));else{char b[20];sprintf(b,"r%d",c->i);sqlite3_result_text(ctx,b,-1,SQLITE_TRANSIENT);}return SQLITE_OK;}
static int tabRowid(sqlite3_vtab_cursor*cur,sqlite3_int64*r){*r=((TabCur*)cur)->i;return SQLITE_OK;}
static sqlite3_module tabMod={0,tabCreate,tabConnect,tabBest,tabDisconnect,tabDestroy,tabOpen,tabClose,tabFilter,tabNext,tabEof,tabColumn,tabRowid};

/* ---- seq ---- */
typedef struct { sqlite3_vtab_cursor base; int v, stop, start; } SeqCur;
static int seqConnect(sqlite3*db,void*aux,int argc,const char*const*argv,sqlite3_vtab**pp,char**err){
  printf("seq connect %d\n",argc);
  sqlite3_declare_vtab(db,"CREATE TABLE x(value, start hidden, stop HIDDEN)");
  *pp=sqlite3_malloc(sizeof(sqlite3_vtab));memset(*pp,0,sizeof(sqlite3_vtab));return SQLITE_OK;}
static int seqBest(sqlite3_vtab*tab,sqlite3_index_info*p){
  int argv=0,idx=0;
  printf("SBI");for(int i=0;i<p->nConstraint;i++)printf(" %d:%d%s",p->aConstraint[i].iColumn,p->aConstraint[i].op,p->aConstraint[i].usable?"u":"");printf("\n");
  for(int i=0;i<p->nConstraint;i++){if(p->aConstraint[i].op==SQLITE_INDEX_CONSTRAINT_EQ&&p->aConstraint[i].iColumn==1){if(!p->aConstraint[i].usable)return SQLITE_CONSTRAINT;p->aConstraintUsage[i].argvIndex=++argv;p->aConstraintUsage[i].omit=1;idx|=1;break;}}
  for(int i=0;i<p->nConstraint;i++){if(p->aConstraint[i].op==SQLITE_INDEX_CONSTRAINT_EQ&&p->aConstraint[i].iColumn==2){if(!p->aConstraint[i].usable)return SQLITE_CONSTRAINT;p->aConstraintUsage[i].argvIndex=++argv;p->aConstraintUsage[i].omit=1;idx|=2;break;}}
  p->idxNum=idx;p->estimatedCost=idx?10:1000;p->estimatedRows=idx?5:100;
  return SQLITE_OK;}
static int seqOpen(sqlite3_vtab*p,sqlite3_vtab_cursor**pp){SeqCur*c=sqlite3_malloc(sizeof(SeqCur));memset(c,0,sizeof(*c));*pp=&c->base;return SQLITE_OK;}
static int seqFilter(sqlite3_vtab_cursor*cur,int idx,const char*s,int argc,sqlite3_value**argv){
  SeqCur*c=(SeqCur*)cur;int k=0;c->start=1;c->stop=5;
  if(idx&1)c->start=sqlite3_value_int(argv[k++]);
  if(idx&2)c->stop=sqlite3_value_int(argv[k++]);
  c->v=c->start;printf("SF %d %d %d\n",idx,c->start,c->stop);return SQLITE_OK;}
static int seqNext(sqlite3_vtab_cursor*cur){((SeqCur*)cur)->v++;return SQLITE_OK;}
static int seqEof(sqlite3_vtab_cursor*cur){SeqCur*c=(SeqCur*)cur;return c->v>c->stop;}
static int seqColumn(sqlite3_vtab_cursor*cur,sqlite3_context*ctx,int i){SeqCur*c=(SeqCur*)cur;sqlite3_result_int(ctx,i==0?c->v:i==1?c->start:c->stop);return SQLITE_OK;}
static int seqRowid(sqlite3_vtab_cursor*cur,sqlite3_int64*r){*r=((SeqCur*)cur)->v;return SQLITE_OK;}
static sqlite3_module seqMod={0,0,seqConnect,seqBest,tabDisconnect,tabDisconnect,seqOpen,tabClose,seqFilter,seqNext,seqEof,seqColumn,seqRowid};

/* ---- kv: a writable table that logs its transactions ---- */
typedef struct { sqlite3_int64 id; char k[32], v[32]; int nochg; } KvRow;
typedef struct { KvRow r[64]; int n; } KvData;
typedef struct { sqlite3_vtab base; sqlite3*db; char name[32]; KvData d, snap[10]; } KvTab;
typedef struct { sqlite3_vtab_cursor base; int i, idx; sqlite3_int64 rid; char arg[32]; } KvCur;
static int kvNew(sqlite3*db,void*aux,int argc,const char*const*argv,sqlite3_vtab**pp,char**err){
  printf("kv new %s\n",argv[2]);
  sqlite3_declare_vtab(db,"CREATE TABLE x(k, v)");
  sqlite3_vtab_config(db,SQLITE_VTAB_CONSTRAINT_SUPPORT,1);
  KvTab*t=sqlite3_malloc(sizeof(KvTab));memset(t,0,sizeof(*t));t->db=db;snprintf(t->name,32,"%s",argv[2]);*pp=&t->base;return SQLITE_OK;}
static int kvBest(sqlite3_vtab*tab,sqlite3_index_info*p){
  int argv=0,idx=0;
  printf("KBI");for(int i=0;i<p->nConstraint;i++)printf(" %d:%d%s",p->aConstraint[i].iColumn,p->aConstraint[i].op,p->aConstraint[i].usable?"u":"");printf("\n");
  for(int i=0;i<p->nConstraint;i++){struct sqlite3_index_constraint*c=&p->aConstraint[i];if(!c->usable)continue;
    if(c->iColumn==-1&&c->op==SQLITE_INDEX_CONSTRAINT_EQ&&!idx){p->aConstraintUsage[i].argvIndex=++argv;p->aConstraintUsage[i].omit=1;idx=1;}
    else if(c->iColumn==1&&c->op==SQLITE_INDEX_CONSTRAINT_MATCH&&!idx){p->aConstraintUsage[i].argvIndex=++argv;p->aConstraintUsage[i].omit=1;idx=2;}
    else if(c->iColumn==1&&c->op==150&&!idx){p->aConstraintUsage[i].argvIndex=++argv;p->aConstraintUsage[i].omit=1;idx=4;}}
  p->idxNum=idx;p->estimatedCost=idx==1?1:idx?10:100;p->estimatedRows=idx==1?1:10;if(idx==1)p->idxFlags=SQLITE_INDEX_SCAN_UNIQUE;
  return SQLITE_OK;}
static int kvOpen(sqlite3_vtab*p,sqlite3_vtab_cursor**pp){KvCur*c=sqlite3_malloc(sizeof(KvCur));memset(c,0,sizeof(*c));*pp=&c->base;return SQLITE_OK;}
static int kvOk(KvCur*c){KvTab*t=(KvTab*)c->base.pVtab;KvRow*r=&t->d.r[c->i];
  if(c->idx==1)return r->id==c->rid; if(c->idx==2||c->idx==4)return strstr(r->v,c->arg)!=0; return 1;}
static void kvSkip(KvCur*c){KvTab*t=(KvTab*)c->base.pVtab;while(c->i<t->d.n&&!kvOk(c))c->i++;}
static int kvFilter(sqlite3_vtab_cursor*cur,int idx,const char*s,int argc,sqlite3_value**argv){
  KvCur*c=(KvCur*)cur;c->idx=idx;c->i=0;
  if(idx==1)c->rid=sqlite3_value_int64(argv[0]);
  if(idx==2||idx==4)snprintf(c->arg,32,"%s",sqlite3_value_text(argv[0]));
  printf("KF %d\n",idx);kvSkip(c);return SQLITE_OK;}
static int kvNext(sqlite3_vtab_cursor*cur){KvCur*c=(KvCur*)cur;c->i++;kvSkip(c);return SQLITE_OK;}
static int kvEof(sqlite3_vtab_cursor*cur){KvCur*c=(KvCur*)cur;return c->i>=((KvTab*)cur->pVtab)->d.n;}
static int kvColumn(sqlite3_vtab_cursor*cur,sqlite3_context*ctx,int i){KvCur*c=(KvCur*)cur;KvRow*r=&((KvTab*)cur->pVtab)->d.r[c->i];
  if(sqlite3_vtab_nochange(ctx)){printf("KC nochange %d\n",i);return SQLITE_OK;}
  sqlite3_result_text(ctx,i==0?r->k:r->v,-1,SQLITE_TRANSIENT);return SQLITE_OK;}
static int kvRowid(sqlite3_vtab_cursor*cur,sqlite3_int64*r){KvCur*c=(KvCur*)cur;*r=((KvTab*)cur->pVtab)->d.r[c->i].id;return SQLITE_OK;}
static int kvFind(KvData*d,sqlite3_int64 id){for(int i=0;i<d->n;i++)if(d->r[i].id==id)return i;return -1;}
static const char*vs(sqlite3_value*v){if(sqlite3_value_nochange(v))return "~";const char*z=(const char*)sqlite3_value_text(v);return z?z:"NULL";}
static int kvUpdate(sqlite3_vtab*tab,int argc,sqlite3_value**argv,sqlite3_int64*pRowid){
  KvTab*t=(KvTab*)tab;KvData*d=&t->d;
  printf("KU %d oc=%d",argc,sqlite3_vtab_on_conflict(t->db));for(int i=0;i<argc;i++)printf(" %s",vs(argv[i]));printf("\n");
  if(argc==1){int j=kvFind(d,sqlite3_value_int64(argv[0]));if(j>=0){memmove(&d->r[j],&d->r[j+1],(d->n-j-1)*sizeof(KvRow));d->n--;}return SQLITE_OK;}
  sqlite3_int64 id;
  if(sqlite3_value_type(argv[1])==SQLITE_NULL){id=0;for(int i=0;i<d->n;i++)if(d->r[i].id>id)id=d->r[i].id;id++;}else id=sqlite3_value_int64(argv[1]);
  int old=sqlite3_value_type(argv[0])==SQLITE_NULL?-1:kvFind(d,sqlite3_value_int64(argv[0]));
  int ex=kvFind(d,id);
  if(ex>=0&&ex!=old){
    if(sqlite3_vtab_on_conflict(t->db)==SQLITE_REPLACE){memmove(&d->r[ex],&d->r[ex+1],(d->n-ex-1)*sizeof(KvRow));d->n--;if(old>ex)old--;}
    else{sqlite3_free(tab->zErrMsg);tab->zErrMsg=sqlite3_mprintf("kv: duplicate rowid %lld",id);return SQLITE_CONSTRAINT;}}
  KvRow*r;
  if(old>=0)r=&d->r[old];else{r=&d->r[d->n++];}
  r->id=id;
  if(!sqlite3_value_nochange(argv[2]))snprintf(r->k,32,"%s",vs(argv[2]));
  if(!sqlite3_value_nochange(argv[3]))snprintf(r->v,32,"%s",vs(argv[3]));
  *pRowid=id;return SQLITE_OK;}
static int kvBegin(sqlite3_vtab*tab){KvTab*t=(KvTab*)tab;printf("K begin %s\n",t->name);t->snap[0]=t->d;return SQLITE_OK;}
static int kvSync(sqlite3_vtab*tab){printf("K sync %s\n",((KvTab*)tab)->name);return SQLITE_OK;}
static int kvCommit(sqlite3_vtab*tab){printf("K commit %s\n",((KvTab*)tab)->name);return SQLITE_OK;}
static int kvRollback(sqlite3_vtab*tab){KvTab*t=(KvTab*)tab;printf("K rollback %s\n",t->name);t->d=t->snap[0];return SQLITE_OK;}
static int kvSavepoint(sqlite3_vtab*tab,int i){KvTab*t=(KvTab*)tab;printf("K savepoint %d\n",i);if(i<9)t->snap[i+1]=t->d;return SQLITE_OK;}
static int kvRelease(sqlite3_vtab*tab,int i){printf("K release %d\n",i);return SQLITE_OK;}
static int kvRollbackTo(sqlite3_vtab*tab,int i){KvTab*t=(KvTab*)tab;printf("K rollbackto %d\n",i);if(i<9)t->d=t->snap[i+1];return SQLITE_OK;}
static void kvInstr(sqlite3_context*ctx,int n,sqlite3_value**a){const char*x=(const char*)sqlite3_value_text(a[0]),*y=(const char*)sqlite3_value_text(a[1]);sqlite3_result_int(ctx,x&&y&&strstr(x,y)?100:0);}
static void kvMatchF(sqlite3_context*ctx,int n,sqlite3_value**a){const char*x=(const char*)sqlite3_value_text(a[1]),*y=(const char*)sqlite3_value_text(a[0]);sqlite3_result_int(ctx,x&&y&&strstr(x,y)!=0);}
static int kvFindFunction(sqlite3_vtab*tab,int n,const char*z,void(**pf)(sqlite3_context*,int,sqlite3_value**),void**pa){
  printf("K find %s %d\n",z,n);
  if(strcmp(z,"match")==0&&n==2){*pf=kvMatchF;return 1;}
  if(strcmp(z,"instr")==0&&n==2){*pf=kvInstr;return 150;}
  return 0;}
static int kvRename(sqlite3_vtab*tab,const char*z){KvTab*t=(KvTab*)tab;printf("K rename %s -> %s\n",t->name,z);snprintf(t->name,32,"%s",z);return SQLITE_OK;}
static int kvShadow(const char*z){return strcmp(z,"data")==0;}
static int kvIntegrity(sqlite3_vtab*tab,const char*zSchema,const char*zTab,int f,char**pz){
  printf("K integrity %s %s %d\n",zSchema,zTab,f);if(strcmp(zTab,"bad")==0)*pz=sqlite3_mprintf("kv: %s is bad",zTab);return SQLITE_OK;}
static sqlite3_module kvMod={4,kvNew,kvNew,kvBest,tabDisconnect,tabDisconnect,kvOpen,tabClose,kvFilter,kvNext,kvEof,kvColumn,kvRowid,
  kvUpdate,kvBegin,kvSync,kvCommit,kvRollback,kvFindFunction,kvRename,kvSavepoint,kvRelease,kvRollbackTo,kvShadow,kvIntegrity};

int main(){
  sqlite3*db;sqlite3_open(":memory:",&db);
  sqlite3_create_module(db,"tab",&tabMod,0);
  sqlite3_create_module(db,"seq",&seqMod,0);
  run(db,"CREATE VIRTUAL TABLE t1 USING tab(x, 'y z', (1,2))");
  run(db,"SELECT * FROM t1");
  run(db,"SELECT * FROM t1 WHERE a=3");
  run(db,"SELECT a,c FROM t1 WHERE b=2 ORDER BY a");
  run(db,"SELECT a FROM t1 WHERE a>7");
  run(db,"SELECT a FROM t1 WHERE a IN (2,5,9)");
  run(db,"SELECT a FROM t1 ORDER BY a DESC LIMIT 3");
  run(db,"SELECT a FROM t1 LIMIT 3");
  run(db,"SELECT a FROM t1 LIMIT 2 OFFSET 3");
  run(db,"SELECT a FROM t1 WHERE c='r4' LIMIT 3");
  run(db,"SELECT rowid, a FROM t1 WHERE rowid=4");
  run(db,"SELECT a FROM t1 WHERE b!=3 AND c IS NOT NULL");
  run(db,"SELECT a FROM t1 WHERE c LIKE 'r1%' AND b IS NOT 4");
  run(db,"SELECT a FROM t1 WHERE c MATCH 'x'");
  run(db,"SELECT x.a, y.a FROM t1 x, t1 y WHERE x.a=y.b AND x.a<3");
  run(db,"SELECT DISTINCT b FROM t1");
  run(db,"SELECT b, count(*) FROM t1 GROUP BY b");
  run(db,"SELECT count(*) FROM t1 WHERE a=99");
  run(db,"SELECT * FROM seq");
  run(db,"SELECT * FROM seq(2,4)");
  run(db,"SELECT value, start FROM seq(3)");
  run(db,"SELECT * FROM seq(1,2,3)");
  run(db,"SELECT * FROM t1(1)");
  run(db,"SELECT s.value, t1.c FROM seq(1,3) s JOIN t1 ON t1.a=s.value");
  run(db,"SELECT t1.a, s.value FROM t1, seq(t1.b, 2) s WHERE t1.a<4");
  run(db,"SELECT * FROM seq WHERE stop=2");
  run(db,"SELECT sql FROM sqlite_master");
  run(db,"PRAGMA table_info(t1)");
  run(db,"PRAGMA table_xinfo(seq)");
  run(db,"EXPLAIN QUERY PLAN SELECT * FROM t1 WHERE a=3");
  run(db,"EXPLAIN QUERY PLAN SELECT * FROM t1 x, seq(x.a)");
  run(db,"CREATE VIRTUAL TABLE t2 USING nosuch");
  run(db,"CREATE VIRTUAL TABLE seq2 USING seq");
  run(db,"CREATE VIRTUAL TABLE t4 USING tab(fail)");
  run(db,"CREATE VIRTUAL TABLE t5 USING tab(nodecl)");
  run(db,"SELECT name FROM sqlite_master");
  run(db,"CREATE INDEX i ON t1(a)");
  run(db,"CREATE TRIGGER tr AFTER INSERT ON t1 BEGIN SELECT 1; END");
  run(db,"INSERT INTO t1 VALUES(1,2,3)");
  run(db,"CREATE VIRTUAL TABLE t1 USING tab");
  run(db,"CREATE VIRTUAL TABLE IF NOT EXISTS t1 USING tab");
  run(db,"CREATE VIRTUAL TABLE temp.t3 USING tab");
  run(db,"SELECT count(*) FROM t3");
  run(db,"DROP TABLE seq");
  run(db,"DROP TABLE t1");
  run(db,"SELECT * FROM t1");
  run(db,"SELECT name FROM sqlite_master");
  sqlite3_close(db);
  remove("/tmp/vt/v.db");
  sqlite3_open("/tmp/vt/v.db",&db);
  sqlite3_create_module(db,"tab",&tabMod,0);
  run(db,"CREATE TABLE n(x); CREATE VIRTUAL TABLE v USING tab(1)");
  sqlite3_close(db);
  sqlite3_open("/tmp/vt/v.db",&db);
  run(db,"SELECT count(*) FROM n");
  run(db,"SELECT count(*) FROM v");
  sqlite3_create_module(db,"tab",&tabMod,0);
  run(db,"SELECT a FROM v WHERE a=2");
  run(db,"SELECT a FROM v WHERE a=3");
  sqlite3_create_module(db,"tab",0,0);
  run(db,"SELECT a FROM v WHERE a=2");
  run(db,"DROP TABLE v");
  sqlite3_create_module(db,"tab",&tabMod,0);
  run(db,"DROP TABLE v");
  run(db,"SELECT name FROM sqlite_master");
  sqlite3_close(db);
  sqlite3_open(":memory:",&db);
  sqlite3_create_module(db,"kv",&kvMod,0);
  run(db,"CREATE VIRTUAL TABLE w USING kv");
  run(db,"INSERT INTO w VALUES('a','apple'),('b','banana')");
  run(db,"INSERT INTO w(rowid,k,v) VALUES(10,'c','cherry')");
  run(db,"SELECT rowid,* FROM w");
  run(db,"UPDATE w SET v='avocado' WHERE rowid=1");
  run(db,"UPDATE w SET k=upper(k)");
  run(db,"UPDATE w SET rowid=rowid+100 WHERE k='C'");
  run(db,"SELECT rowid,* FROM w");
  run(db,"DELETE FROM w WHERE rowid=2");
  run(db,"INSERT INTO w(rowid,k,v) VALUES(110,'d','dup')");
  run(db,"INSERT OR REPLACE INTO w(rowid,k,v) VALUES(110,'d','date')");
  run(db,"INSERT OR IGNORE INTO w(rowid,k,v) VALUES(110,'e','x')");
  run(db,"INSERT OR FAIL INTO w(rowid,k,v) VALUES(111,'f','x'),(110,'e','x')");
  run(db,"SELECT rowid,* FROM w");
  run(db,"BEGIN; INSERT INTO w VALUES('f','fig'); SAVEPOINT s1; INSERT INTO w VALUES('g','grape'); ROLLBACK TO s1; RELEASE s1; COMMIT");
  run(db,"SELECT rowid,* FROM w");
  run(db,"BEGIN; DELETE FROM w; ROLLBACK");
  run(db,"SELECT count(*) FROM w");
  run(db,"SELECT k FROM w WHERE v MATCH 'an'");
  run(db,"SELECT k, v MATCH 'a' FROM w");
  run(db,"SELECT k FROM w WHERE instr(v,'ig')");
  run(db,"SELECT k, instr(v,'a') FROM w");
  run(db,"UPDATE w SET k='z' FROM (SELECT 1 AS one) AS o WHERE w.rowid=1");
  run(db,"SELECT rowid,* FROM w");
  run(db,"INSERT INTO w VALUES(1,2) ON CONFLICT DO NOTHING");
  run(db,"ALTER TABLE w RENAME TO w2");
  run(db,"SELECT k FROM w2");
  run(db,"CREATE TABLE w2_data(x); CREATE TABLE w2_other(x)");
  run(db,"PRAGMA table_list");
  run(db,"PRAGMA integrity_check");
  run(db,"CREATE VIRTUAL TABLE bad USING kv");
  run(db,"PRAGMA quick_check");
  run(db,"ALTER TABLE w2 ADD COLUMN z");
  run(db,"PRAGMA module_list");
  run(db,"DROP TABLE w2");
  run(db,"SELECT name FROM sqlite_master");
  sqlite3_close(db);
  return 0;}
