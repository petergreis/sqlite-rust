/* Reference output for crates/sqlite3/tests/api_backup.rs: build with the
** amalgamation (gcc -I<amal> api_backup.c <amal>/sqlite3.c -lm) and run in
** an empty directory; its output is tests/data/api_backup.expected. */
#include "sqlite3.h"
#include <stdio.h>
static int cb(void*p,int n,char**v,char**c){for(int i=0;i<n;i++)printf("%s%s",i?"|":"",v[i]?v[i]:"NULL");printf("\n");return 0;}
static void run(sqlite3*db,const char*s){char*e=0;printf("> %s\n",s);int rc=sqlite3_exec(db,s,cb,0,&e);if(rc)printf("ERR %d %s\n",sqlite3_extended_errcode(db),e);}
static void st(sqlite3_backup*b,int n){int rc=sqlite3_backup_step(b,n);printf("step %d -> %d rem=%d pc=%d\n",n,rc,sqlite3_backup_remaining(b),sqlite3_backup_pagecount(b));}
int main(){
  sqlite3*s,*d,*o;sqlite3_backup*b;setvbuf(stdout,0,_IONBF,0);
  sqlite3_open("src.db",&s);sqlite3_open("dst.db",&d);sqlite3_open("src.db",&o);
  run(s,"PRAGMA page_size=1024; CREATE TABLE t(x); WITH RECURSIVE c(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM c WHERE i<200) INSERT INTO t SELECT randomblob(300) FROM c; CREATE INDEX tx ON t(x)");
  run(d,"CREATE TABLE junk(y); INSERT INTO junk VALUES(1)");
  b=sqlite3_backup_init(d,"main",s,"main");printf("init %s\n",b?"ok":sqlite3_errmsg(d));
  st(b,5);st(b,5);
  run(s,"UPDATE t SET x=zeroblob(10) WHERE rowid<=3");   /* same connection: updated in place */
  st(b,10);
  st(b,-1);
  {const char*m0=sqlite3_errmsg(d);printf("finish %d %s\n",sqlite3_backup_finish(b),m0);}
  run(d,"SELECT count(*), sum(length(x)) FROM t; PRAGMA integrity_check; PRAGMA page_size");
  /* restart: another connection writes the source */
  b=sqlite3_backup_init(d,"main",s,"main");
  st(b,10);
  run(o,"DELETE FROM t WHERE rowid>150");
  st(b,10);st(b,-1);
  printf("finish %d\n",sqlite3_backup_finish(b));
  run(d,"SELECT count(*) FROM t; PRAGMA integrity_check");
  /* errors */
  b=sqlite3_backup_init(d,"nosuch",s,"main");printf("init %s %s\n",b?"ok":"NULL",sqlite3_errmsg(d));
  b=sqlite3_backup_init(d,"main",s,"nosuch");printf("init %s %s\n",b?"ok":"NULL",sqlite3_errmsg(d));
  run(d,"BEGIN; SELECT count(*) FROM t");
  b=sqlite3_backup_init(d,"main",s,"main");printf("init %s %s\n",b?"ok":"NULL",sqlite3_errmsg(d));
  run(d,"COMMIT");
  /* source in a write transaction: BUSY */
  b=sqlite3_backup_init(d,"main",s,"main");
  run(s,"BEGIN; INSERT INTO t VALUES(1)");
  st(b,5);
  run(s,"COMMIT");
  st(b,-1);
  printf("finish %d\n",sqlite3_backup_finish(b));
  /* destination with another page size, in WAL: READONLY */
  sqlite3*w;sqlite3_open("wal.db",&w);run(w,"PRAGMA page_size=4096; PRAGMA journal_mode=WAL; CREATE TABLE q(z)");
  b=sqlite3_backup_init(w,"main",s,"main");st(b,-1);{const char*m0=sqlite3_errmsg(w);printf("finish %d %s\n",sqlite3_backup_finish(b),m0);}
  /* into memory, then a temp source */
  sqlite3*m;sqlite3_open(":memory:",&m);
  b=sqlite3_backup_init(m,"main",s,"main");st(b,-1);printf("finish %d\n",sqlite3_backup_finish(b));
  run(m,"SELECT count(*) FROM t; PRAGMA page_size");
  run(s,"CREATE TEMP TABLE tt(a); INSERT INTO tt VALUES(42)");
  b=sqlite3_backup_init(m,"main",s,"temp");st(b,-1);printf("finish %d\n",sqlite3_backup_finish(b));
  run(m,"SELECT * FROM tt");
  /* a larger destination page size than the source */
  sqlite3*l;sqlite3_open("big.db",&l);run(l,"PRAGMA page_size=8192; CREATE TABLE z(a); INSERT INTO z VALUES(randomblob(9000))");
  b=sqlite3_backup_init(l,"main",s,"main");st(b,-1);printf("finish %d\n",sqlite3_backup_finish(b));
  run(l,"SELECT count(*) FROM t; PRAGMA integrity_check; PRAGMA page_size");
  /* detach while backing up */
  run(d,"ATTACH 'att.db' AS a; CREATE TABLE a.k(v); INSERT INTO a.k VALUES(1)");
  b=sqlite3_backup_init(m,"main",d,"a");st(b,1);run(d,"DETACH a");printf("finish %d\n",sqlite3_backup_finish(b));run(d,"DETACH a");
  sqlite3_close(s);sqlite3_close(d);sqlite3_close(o);sqlite3_close(w);sqlite3_close(m);sqlite3_close(l);
  return 0;}
