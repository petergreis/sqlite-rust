/* Reference output for crates/sqlite3/tests/api_hooks.rs: build with the
** amalgamation (gcc -I<amal> api_hooks.c <amal>/sqlite3.c -lm) and run in
** /tmp/hk; its output is tests/data/api_hooks.expected. */
#include "sqlite3.h"
#include <stdio.h>
static int cb(void*p,int n,char**v,char**c){for(int i=0;i<n;i++)printf("%s%s",i?"|":"",v[i]?v[i]:"NULL");printf("\n");return 0;}
static void run(sqlite3*db,const char*s){char*e=0;int rc=sqlite3_exec(db,s,cb,0,&e);if(rc)printf("ERR %d %s\n",sqlite3_extended_errcode(db),e);}
static void upd(void*p,int op,const char*d,const char*t,sqlite3_int64 r){printf("U %d %s %s %lld\n",op,d,t,r);}
static int ncommit=0,veto=0;static int com(void*p){ncommit++;printf("C\n");return veto;}
static void rb(void*p){printf("R\n");}
static int nprog=0,stopat=0;static int prog(void*p){nprog++;return stopat && nprog>=stopat;}
static int walret=0;static int walh(void*p,sqlite3*db,const char*d,int n){printf("W %s %d\n",d,n);return walret;}
static int busy(void*p,int n){printf("B %d\n",n);return n<3;}
int main(){sqlite3*db;sqlite3_open(":memory:",&db);
sqlite3_update_hook(db,upd,0);sqlite3_commit_hook(db,com,0);sqlite3_rollback_hook(db,rb,0);
run(db,"ATTACH ':memory:' AS aux");
run(db,"CREATE TABLE t(a INTEGER PRIMARY KEY, b UNIQUE); CREATE TABLE w(k PRIMARY KEY, v) WITHOUT ROWID; CREATE TABLE aux.x(y)");
run(db,"INSERT INTO t VALUES(1,'a'),(2,'b'); INSERT INTO w VALUES(1,2); INSERT INTO aux.x VALUES(5)");
run(db,"UPDATE t SET b='c' WHERE a=2; UPDATE t SET a=10 WHERE a=1");
run(db,"INSERT OR REPLACE INTO t VALUES(3,'c')");
run(db,"INSERT INTO t VALUES(3,'z') ON CONFLICT(a) DO UPDATE SET b='zz'");
run(db,"DELETE FROM t WHERE a=10; DELETE FROM aux.x");
run(db,"CREATE TABLE log(v); CREATE TRIGGER tr AFTER INSERT ON t BEGIN INSERT INTO log VALUES(new.a); END; INSERT INTO t VALUES(7,'q')");
run(db,"DELETE FROM t");
run(db,"BEGIN; INSERT INTO t VALUES(8,'r'); ROLLBACK");
run(db,"BEGIN; SELECT 1; COMMIT");
run(db,"INSERT INTO t VALUES(8,'a'); INSERT INTO t VALUES(9,'a')");
veto=1;run(db,"INSERT INTO t VALUES(20,'v')");veto=0;run(db,"SELECT count(*) FROM t WHERE a=20");
printf("commits %d\n",ncommit);
sqlite3_update_hook(db,0,0);sqlite3_commit_hook(db,0,0);sqlite3_rollback_hook(db,0,0);
sqlite3_progress_handler(db,10,prog,0);
run(db,"WITH RECURSIVE c(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM c WHERE i<100) SELECT sum(i) FROM c");
printf("prog %d\n",nprog);nprog=0;stopat=5;
run(db,"WITH RECURSIVE c(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM c WHERE i<100) SELECT sum(i) FROM c");
printf("prog %d\n",nprog);sqlite3_progress_handler(db,0,0,0);nprog=0;stopat=0;
run(db,"SELECT 1");printf("prog %d\n",nprog);
sqlite3_close(db);
remove("/tmp/hk/b.db");sqlite3*d1,*d2;sqlite3_open("/tmp/hk/b.db",&d1);sqlite3_open("/tmp/hk/b.db",&d2);
run(d1,"CREATE TABLE t(x); BEGIN IMMEDIATE; INSERT INTO t VALUES(1)");
sqlite3_busy_handler(d2,busy,0);run(d2,"INSERT INTO t VALUES(2)");run(d2,"SELECT count(*) FROM t");
sqlite3_busy_timeout(d2,30);run(d2,"INSERT INTO t VALUES(2)");run(d2,"PRAGMA busy_timeout");
run(d1,"COMMIT");run(d2,"INSERT INTO t VALUES(2); SELECT count(*) FROM t");
sqlite3_close(d1);sqlite3_close(d2);
remove("/tmp/hk/w.db");remove("/tmp/hk/w.db-wal");remove("/tmp/hk/w.db-shm");sqlite3_open("/tmp/hk/w.db",&db);
run(db,"PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint");
run(db,"CREATE TABLE t(x); INSERT INTO t VALUES(1)");
{int a=0,b=0;int rc=sqlite3_wal_checkpoint_v2(db,0,SQLITE_CHECKPOINT_PASSIVE,&a,&b);printf("ck %d %d %d\n",rc,a,b);}
run(db,"PRAGMA wal_autocheckpoint=3");
run(db,"INSERT INTO t VALUES(2)");run(db,"INSERT INTO t VALUES(3)");run(db,"INSERT INTO t VALUES(4)");run(db,"PRAGMA wal_checkpoint");
sqlite3_wal_hook(db,walh,0);run(db,"PRAGMA wal_autocheckpoint");
run(db,"INSERT INTO t VALUES(5); BEGIN; INSERT INTO t VALUES(6); INSERT INTO t VALUES(7); COMMIT");
walret=SQLITE_IOERR;run(db,"INSERT INTO t VALUES(8)");walret=0;run(db,"SELECT count(*) FROM t");
{int a=0,b=0;int rc=sqlite3_wal_checkpoint_v2(db,"nosuch",SQLITE_CHECKPOINT_PASSIVE,&a,&b);printf("ck %d %d %d %s\n",rc,a,b,sqlite3_errmsg(db));}
{int a=0,b=0;int rc=sqlite3_wal_checkpoint_v2(db,"main",SQLITE_CHECKPOINT_TRUNCATE,&a,&b);printf("ck %d %d %d\n",rc,a,b);}
{int rc=sqlite3_wal_checkpoint_v2(db,"main",7,0,0);printf("ck %d\n",rc);}
sqlite3_wal_autocheckpoint(db,0);run(db,"PRAGMA wal_autocheckpoint");run(db,"INSERT INTO t VALUES(9)");
return 0;}
