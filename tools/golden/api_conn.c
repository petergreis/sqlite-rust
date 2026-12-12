/* Reference output for crates/sqlite3/tests/api_conn.rs: build with the
** amalgamation (gcc -I<amal> api_conn.c <amal>/sqlite3.c -lm) and run in
** an empty directory; its output is tests/data/api_conn.expected. */
#include "sqlite3.h"
#include <stdio.h>
#include <string.h>
static int cb(void*p,int n,char**v,char**c){for(int i=0;i<n;i++)printf("%s%s",i?"|":"",v[i]?v[i]:"NULL");printf("\n");return 0;}
static void run(sqlite3*db,const char*s){char*e=0;printf("> %s\n",s);int rc=sqlite3_exec(db,s,cb,0,&e);if(rc)printf("ERR %d %s\n",sqlite3_extended_errcode(db),e);}
static void op(const char*uri,int flags){sqlite3*db=0;int rc=sqlite3_open_v2(uri,&db,flags,0);
  printf("open %s %x -> %d %s",uri,flags,rc,sqlite3_errmsg(db));
  if(rc==0){const char*f=sqlite3_db_filename(db,"main");const char*b=strrchr(f,'/');printf(" file=[%s] ro=%d",b?b+1:f,sqlite3_db_readonly(db,"main"));
    printf(" p=%s",sqlite3_uri_parameter(sqlite3_db_filename(db,"main"),"p")?sqlite3_uri_parameter(sqlite3_db_filename(db,"main"),"p"):"-");}
  printf("\n");sqlite3_close(db);}
int main(){
op("plain.db",6);
op("file:u1.db?p=1&mode=rwc",0x46);
op("file:u1.db",6);  /* no URI flag: a file literally named so */
op("file:u1.db?mode=ro",0x42);
op("file:u1.db?mode=rwc",0x41);
op("file:u1.db?mode=xyz",0x46);
op("file:u1.db?cache=weird",0x46);
op("file://otherhost/u1.db",0x46);
op("file://localhost/tmp/ap/u2.db?p=%41%42",0x46);
op("file:u%31.db?p&q=2",0x46);
op("file:u1.db?vfs=nosuch",0x46);
op("file:mem1?mode=memory",0x46);
op("file:u1.db#frag?p=9",0x46);
op("file:u1.db?=x&p=7",0x46);
sqlite3*db;sqlite3_open(":memory:",&db);int v=-5;
printf("fkey %d ",sqlite3_db_config(db,SQLITE_DBCONFIG_ENABLE_FKEY,-1,&v));printf("%d\n",v);
sqlite3_db_config(db,SQLITE_DBCONFIG_ENABLE_FKEY,1,&v);printf("fkey on %d\n",v);
run(db,"PRAGMA foreign_keys");
sqlite3_db_config(db,SQLITE_DBCONFIG_ENABLE_TRIGGER,0,&v);printf("trigger %d\n",v);
run(db,"CREATE TABLE t(a INTEGER PRIMARY KEY AUTOINCREMENT, b TEXT NOT NULL COLLATE nocase, c); CREATE TABLE l(x); CREATE TRIGGER tr AFTER INSERT ON t BEGIN INSERT INTO l VALUES(1); END; INSERT INTO t(b) VALUES('x'); SELECT count(*) FROM l");
sqlite3_db_config(db,SQLITE_DBCONFIG_ENABLE_TRIGGER,1,&v);
sqlite3_db_config(db,SQLITE_DBCONFIG_ENABLE_VIEW,0,&v);run(db,"CREATE VIEW vv AS SELECT 1; SELECT * FROM vv");sqlite3_db_config(db,SQLITE_DBCONFIG_ENABLE_VIEW,1,&v);
sqlite3_db_config(db,SQLITE_DBCONFIG_DQS_DML,0,&v);run(db,"SELECT \"nosuchcol\"");sqlite3_db_config(db,SQLITE_DBCONFIG_DQS_DML,1,&v);run(db,"SELECT \"nosuchcol\"");
sqlite3_db_config(db,SQLITE_DBCONFIG_DEFENSIVE,1,&v);run(db,"PRAGMA writable_schema=ON; UPDATE sqlite_schema SET sql=sql");sqlite3_db_config(db,SQLITE_DBCONFIG_DEFENSIVE,0,&v);
sqlite3_db_config(db,SQLITE_DBCONFIG_ENABLE_COMMENTS,0,&v);run(db,"SELECT 1 -- c");sqlite3_db_config(db,SQLITE_DBCONFIG_ENABLE_COMMENTS,1,&v);
printf("bad %d\n",sqlite3_db_config(db,999,1,&v));
{int d=0;sqlite3_db_config(db,SQLITE_DBCONFIG_FP_DIGITS,6,&d);printf("fp %d\n",d);run(db,"SELECT 1.0/3, CAST(2.0/3 AS TEXT)");
 sqlite3_db_config(db,SQLITE_DBCONFIG_FP_DIGITS,99,&d);printf("fp %d\n",d);sqlite3_db_config(db,SQLITE_DBCONFIG_FP_DIGITS,17,&d);run(db,"SELECT 1.0/3");}
sqlite3_db_config(db,SQLITE_DBCONFIG_MAINDBNAME,"xyz");run(db,"PRAGMA database_list");run(db,"SELECT count(*) FROM xyz.t");
{int l1=sqlite3_limit(db,SQLITE_LIMIT_LENGTH,10);int l2=sqlite3_limit(db,SQLITE_LIMIT_LENGTH,-1);int l3=sqlite3_limit(db,SQLITE_LIMIT_COLUMN,5);int l4=sqlite3_limit(db,99,1);int l5=sqlite3_limit(db,SQLITE_LIMIT_ATTACHED,500);printf("limit %d %d %d %d %d\n",l1,l2,l3,l4,l5);}
run(db,"SELECT length(randomblob(40))");run(db,"CREATE TABLE w(a,b,c,d,e,f)");run(db,"PRAGMA main.user_version");
sqlite3_limit(db,SQLITE_LIMIT_LENGTH,1000000000);sqlite3_limit(db,SQLITE_LIMIT_COLUMN,2000);
{const char*dt,*cs;int nn,pk,ai;int rc;
 const char*cols[]={"a","b","c","rowid","zz",0};
 for(int i=0;i<6;i++){rc=sqlite3_table_column_metadata(db,0,"t",cols[i],&dt,&cs,&nn,&pk,&ai);printf("meta %s %d %s %s %d %d %d %s\n",cols[i]?cols[i]:"NULL",rc,dt?dt:"NULL",cs?cs:"NULL",nn,pk,ai,rc?sqlite3_errmsg(db):"");}
 rc=sqlite3_table_column_metadata(db,"temp","t","a",&dt,&cs,&nn,&pk,&ai);printf("meta temp %d %s\n",rc,sqlite3_errmsg(db));
 rc=sqlite3_table_column_metadata(db,0,"l","rowid",&dt,&cs,&nn,&pk,&ai);printf("meta l.rowid %d %s %s %d\n",rc,dt,cs,pk);}
run(db,"INSERT INTO t(b) VALUES('p'),('q')");printf("changes %lld %lld %lld ac=%d\n",(long long)sqlite3_changes64(db),(long long)sqlite3_total_changes64(db),(long long)sqlite3_last_insert_rowid(db),sqlite3_get_autocommit(db));
sqlite3_set_last_insert_rowid(db,77);run(db,"SELECT last_insert_rowid()");
run(db,"BEGIN");printf("ac=%d txn=%d %d\n",sqlite3_get_autocommit(db),sqlite3_txn_state(db,0),sqlite3_txn_state(db,"temp"));
run(db,"INSERT INTO l VALUES(5)");printf("txn=%d %d %d flush=%d\n",sqlite3_txn_state(db,0),sqlite3_txn_state(db,"xyz"),sqlite3_txn_state(db,"nosuch"),sqlite3_db_cacheflush(db));run(db,"COMMIT");
printf("name %s %s %s ro=%d %d\n",sqlite3_db_name(db,0),sqlite3_db_name(db,1),sqlite3_db_name(db,2)?"?":"NULL",sqlite3_db_readonly(db,"temp"),sqlite3_db_readonly(db,"nosuch"));
sqlite3_close(db);
sqlite3_open_v2("file:u1.db?mode=rwc",&db,0x46,0);run(db,"ATTACH 'file:u3.db?mode=ro' AS a3");run(db,"ATTACH 'file:u1.db?mode=ro' AS a1");run(db,"CREATE TABLE a1.z(y)");run(db,"ATTACH 'file:x?mode=bad' AS a4");run(db,"ATTACH 'file:u1.db?vfs=nosuch' AS a5");sqlite3_close(db);
return 0;}
