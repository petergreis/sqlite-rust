/* Reference output for crates/sqlite3/tests/api_serialize.rs: build with
** the amalgamation (gcc -I<amal> api_serialize.c <amal>/sqlite3.c -lm) and
** run in an empty directory; its output is
** tests/data/api_serialize.expected. */
#include "sqlite3.h"
#include <stdio.h>
#include <string.h>
static int cb(void*p,int n,char**v,char**c){for(int i=0;i<n;i++)printf("%s%s",i?"|":"",v[i]?v[i]:"NULL");printf("\n");return 0;}
static void run(sqlite3*db,const char*s){char*e=0;printf("> %s\n",s);int rc=sqlite3_exec(db,s,cb,0,&e);if(rc)printf("ERR %d %s\n",sqlite3_extended_errcode(db),e);}
static unsigned sum(const unsigned char*p,long long n){unsigned h=0;for(long long i=0;i<n;i++)h=h*31+p[i];return h;}
static unsigned char*dup(const unsigned char*p,long long n,long long cap){unsigned char*q=sqlite3_malloc64(cap);memset(q,0,cap);memcpy(q,p,n);return q;}
int main(){
  sqlite3*a,*b;sqlite3_int64 n;unsigned char*p;
  sqlite3_open("f.db",&a);
  run(a,"PRAGMA page_size=1024; CREATE TABLE t(x,y); WITH RECURSIVE c(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM c WHERE i<50) INSERT INTO t SELECT i, printf('%0100d',i) FROM c");
  p=sqlite3_serialize(a,"main",&n,0);printf("ser main %lld %u\n",n,p?sum(p,n):0);
  {sqlite3_int64 m;unsigned char*q=sqlite3_serialize(a,0,&m,SQLITE_SERIALIZE_NOCOPY);printf("nocopy file %lld %s\n",m,q?"ptr":"NULL");}
  {sqlite3_int64 m=5;unsigned char*q=sqlite3_serialize(a,"nosuch",&m,0);printf("nosuch %lld %s\n",m,q?"ptr":"NULL");}
  sqlite3_open(":memory:",&b);
  printf("deser %d\n",sqlite3_deserialize(b,"main",dup(p,n,n),n,n,SQLITE_DESERIALIZE_FREEONCLOSE));
  printf("filename [%s]\n",sqlite3_db_filename(b,"main"));
  run(b,"SELECT count(*), sum(x), length(group_concat(y)) FROM t; PRAGMA page_size; PRAGMA integrity_check");
  run(b,"INSERT INTO t VALUES(51, randomblob(5000))");
  run(b,"UPDATE t SET y='z' WHERE x=1; SELECT y FROM t WHERE x=1");
  printf("deser %d\n",sqlite3_deserialize(b,"main",dup(p,n,n+100000),n,n+100000,SQLITE_DESERIALIZE_FREEONCLOSE|SQLITE_DESERIALIZE_RESIZEABLE));
  run(b,"INSERT INTO t VALUES(51, zeroblob(5000)); SELECT count(*) FROM t");
  {sqlite3_int64 m;unsigned char*q=sqlite3_serialize(b,0,&m,0);printf("ser memdb %lld %u\n",m,q?sum(q,m):0);sqlite3_free(q);
   q=sqlite3_serialize(b,0,&m,SQLITE_SERIALIZE_NOCOPY);printf("nocopy memdb %lld %s\n",m,q?"ptr":"NULL");}
  printf("deser %d\n",sqlite3_deserialize(b,"main",dup(p,n,n),n,n,SQLITE_DESERIALIZE_FREEONCLOSE|SQLITE_DESERIALIZE_READONLY));
  run(b,"SELECT count(*) FROM t");
  run(b,"DELETE FROM t");
  printf("deser temp %d\n",sqlite3_deserialize(b,"temp",dup(p,n,n),n,n,SQLITE_DESERIALIZE_FREEONCLOSE));
  printf("deser nosuch %d\n",sqlite3_deserialize(b,"nosuch",dup(p,n,n),n,n,SQLITE_DESERIALIZE_FREEONCLOSE));
  run(b,"ATTACH ':memory:' AS aux");
  printf("deser aux %d\n",sqlite3_deserialize(b,"aux",dup(p,n,n),n,n,SQLITE_DESERIALIZE_FREEONCLOSE));
  run(b,"SELECT count(*) FROM aux.t; SELECT count(*) FROM main.t");
  run(b,"BEGIN; SELECT count(*) FROM aux.t");
  printf("deser busy %d\n",sqlite3_deserialize(b,"aux",dup(p,n,n),n,n,SQLITE_DESERIALIZE_FREEONCLOSE));
  run(b,"COMMIT");
  sqlite3_close(b);
  sqlite3_open(":memory:",&b);{sqlite3_int64 m;unsigned char*q=sqlite3_serialize(b,0,&m,0);printf("empty %lld %s\n",m,q?"ptr":"NULL");sqlite3_free(q);}
  sqlite3_close(b);
  sqlite3*c;
  sqlite3_open_v2("file:/shared?vfs=memdb",&b,SQLITE_OPEN_READWRITE|SQLITE_OPEN_CREATE|SQLITE_OPEN_URI,0);
  sqlite3_open_v2("file:/shared?vfs=memdb",&c,SQLITE_OPEN_READWRITE|SQLITE_OPEN_CREATE|SQLITE_OPEN_URI,0);
  run(b,"CREATE TABLE s(v); INSERT INTO s VALUES('hello')");
  run(c,"SELECT * FROM s");
  run(b,"BEGIN; INSERT INTO s VALUES(2)");run(c,"INSERT INTO s VALUES(3)");run(b,"COMMIT");
  run(c,"PRAGMA journal_mode=WAL");
  {sqlite3_int64 m;unsigned char*q=sqlite3_serialize(c,0,&m,SQLITE_SERIALIZE_NOCOPY);printf("nocopy shared %lld %s\n",m,q?"ptr":"NULL");}
  sqlite3_close(b);sqlite3_close(c);
  sqlite3_open_v2("file:/shared?vfs=memdb",&b,SQLITE_OPEN_READWRITE|SQLITE_OPEN_CREATE|SQLITE_OPEN_URI,0);
  run(b,"SELECT count(*) FROM sqlite_schema");
  sqlite3_close(b);
  sqlite3_free(p);sqlite3_close(a);
  return 0;}
