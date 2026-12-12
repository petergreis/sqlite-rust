/* Reference output for crates/sqlite3/tests/api_auth.rs: build with the
** amalgamation (gcc -I<amal> api_auth.c <amal>/sqlite3.c -lm) and run;
** its output is tests/data/api_auth.expected. */
#include "sqlite3.h"
#include <stdio.h>
#include <string.h>
static int cb(void*p,int n,char**v,char**c){for(int i=0;i<n;i++)printf("%s%s",i?"|":"",v[i]?v[i]:"NULL");printf("\n");return 0;}
static void run(sqlite3*db,const char*s){char*e=0;printf("> %s\n",s);int rc=sqlite3_exec(db,s,cb,0,&e);if(rc)printf("ERR %d %s\n",sqlite3_extended_errcode(db),e);}
static int verbose=1;
/* Rules: deny or ignore a (code, arg1, arg2) match. */
static int denyCode=-1; static const char*denyA=0,*denyB=0; static int denyRc=SQLITE_DENY;
static int au(void*p,int code,const char*a,const char*b,const char*c,const char*d){
  if(verbose)printf("  A %d %s %s %s %s\n",code,a?a:"-",b?b:"-",c?c:"-",d?d:"-");
  if(code==denyCode && (!denyA||(a&&!strcmp(a,denyA))) && (!denyB||(b&&!strcmp(b,denyB)))) return denyRc;
  return SQLITE_OK;}
static void rule(int code,const char*a,const char*b,int rc){denyCode=code;denyA=a;denyB=b;denyRc=rc;}
int main(){sqlite3*db;sqlite3_open(":memory:",&db);
sqlite3_set_authorizer(db,au,0);
run(db,"CREATE TABLE t(a INTEGER PRIMARY KEY, b, c DEFAULT (upper('x')))");
run(db,"CREATE TABLE p(k PRIMARY KEY); CREATE TABLE ch(x REFERENCES p(k))");
run(db,"PRAGMA foreign_keys=ON");
run(db,"INSERT INTO t(b) VALUES(1),(2)");
run(db,"INSERT INTO p VALUES(1); INSERT INTO ch VALUES(1)");
run(db,"SELECT a, b, c FROM t WHERE b>0 ORDER BY a");
run(db,"SELECT count(*) FROM t");
run(db,"CREATE VIEW v AS SELECT a, b+1 AS bb FROM t");
run(db,"SELECT * FROM v");
run(db,"SELECT * FROM (SELECT b FROM t) AS sq");
run(db,"UPDATE t SET b=b+1 WHERE a=1");
run(db,"CREATE TEMP TRIGGER tr AFTER UPDATE ON t BEGIN INSERT INTO p VALUES(new.b*100); END");
run(db,"UPDATE t SET b=5 WHERE a=2");
run(db,"DELETE FROM t WHERE a=1");
run(db,"CREATE INDEX tb ON t(b); DROP INDEX tb");
run(db,"WITH RECURSIVE r(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM r WHERE i<3) SELECT * FROM r");
run(db,"BEGIN; SAVEPOINT s; RELEASE s; COMMIT");
run(db,"ATTACH ':memory:' AS aux; DETACH aux");
run(db,"ANALYZE; REINDEX t");
run(db,"ALTER TABLE t ADD COLUMN d; ALTER TABLE t RENAME COLUMN d TO e; ALTER TABLE t DROP COLUMN e");
run(db,"PRAGMA user_version");
run(db,"CREATE TABLE t2(x); INSERT INTO t2 SELECT * FROM p");
run(db,"DROP TRIGGER tr; DROP VIEW v; DROP TABLE t2");
verbose=0;
rule(SQLITE_READ,"t","b",SQLITE_IGNORE);run(db,"SELECT a, b FROM t");
rule(SQLITE_READ,"t","b",SQLITE_DENY);run(db,"SELECT a, b FROM t");
rule(SQLITE_DELETE,"t",0,SQLITE_IGNORE);run(db,"DELETE FROM t; SELECT count(*) FROM t");
rule(SQLITE_INSERT,"t",0,SQLITE_DENY);run(db,"INSERT INTO t(b) VALUES(9)");
rule(SQLITE_UPDATE,"t","b",SQLITE_IGNORE);run(db,"UPDATE t SET b=77; SELECT b FROM t");
rule(SQLITE_FUNCTION,0,"upper",SQLITE_DENY);run(db,"SELECT upper('a')");run(db,"INSERT INTO t(b) VALUES(3)");
rule(SQLITE_FUNCTION,0,"lower",SQLITE_IGNORE);run(db,"SELECT lower('A')");
rule(SQLITE_SELECT,0,0,SQLITE_DENY);run(db,"SELECT 1");
rule(SQLITE_PRAGMA,"user_version",0,SQLITE_DENY);run(db,"PRAGMA user_version=3");
rule(SQLITE_TRANSACTION,"BEGIN",0,SQLITE_DENY);run(db,"BEGIN");
rule(SQLITE_CREATE_TABLE,0,0,SQLITE_DENY);run(db,"CREATE TABLE z(y)");
rule(SQLITE_DROP_TABLE,0,0,SQLITE_DENY);run(db,"DROP TABLE ch");
rule(SQLITE_ALTER_TABLE,0,0,SQLITE_DENY);run(db,"ALTER TABLE t RENAME TO t9");
rule(SQLITE_RECURSIVE,0,0,SQLITE_DENY);run(db,"WITH RECURSIVE r(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM r WHERE i<3) SELECT * FROM r");
rule(SQLITE_READ,"p","k",SQLITE_IGNORE);run(db,"INSERT INTO ch VALUES(1)");
rule(SQLITE_READ,"t","a",77);run(db,"SELECT a FROM t");
rule(SQLITE_CREATE_INDEX,0,0,SQLITE_DENY);run(db,"CREATE INDEX ti ON t(b)");
rule(SQLITE_ATTACH,0,0,SQLITE_DENY);run(db,"ATTACH 'x.db' AS x");
sqlite3_set_authorizer(db,0,0);run(db,"SELECT a, b FROM t");
sqlite3_close(db);return 0;}
