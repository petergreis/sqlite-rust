/* Reference output for crates/sqlite3/tests/api_trace.rs: build with the
** amalgamation (gcc -I<amal> api_trace.c <amal>/sqlite3.c -lm) and run;
** its output is tests/data/api_trace.expected. */
#include "sqlite3.h"
#include <stdio.h>
static int cb(void*p,int n,char**v,char**c){for(int i=0;i<n;i++)printf("%s%s",i?"|":"",v[i]?v[i]:"NULL");printf("\n");return 0;}
static void run(sqlite3*db,const char*s){char*e=0;int rc=sqlite3_exec(db,s,cb,0,&e);if(rc)printf("ERR %d %s\n",sqlite3_extended_errcode(db),e);}
static int nprof=0;
static int tr(unsigned t,void*c,void*p,void*x){
  if(t==SQLITE_TRACE_STMT){char*e=sqlite3_expanded_sql((sqlite3_stmt*)p);printf("STMT [%s] [%s]\n",(char*)x,e?e:"(null)");sqlite3_free(e);}
  else if(t==SQLITE_TRACE_ROW){printf("ROW [%s]\n",sqlite3_sql((sqlite3_stmt*)p));}
  else if(t==SQLITE_TRACE_PROFILE){if(*(sqlite3_int64*)x>=0)nprof++;}
  else if(t==SQLITE_TRACE_CLOSE){printf("CLOSE\n");}
  return 0;}
static void leg(void*c,const char*z){printf("LEGACY [%s]\n",z);}
int main(){sqlite3*db;sqlite3_open(":memory:",&db);
sqlite3_trace_v2(db,SQLITE_TRACE_STMT|SQLITE_TRACE_ROW|SQLITE_TRACE_PROFILE|SQLITE_TRACE_CLOSE,tr,0);
run(db,"CREATE TABLE t(a,b); CREATE TABLE log(x); CREATE TRIGGER tr AFTER INSERT ON t BEGIN INSERT INTO log VALUES(new.a); END;");
run(db,"INSERT INTO t VALUES(1,2); SELECT * FROM t; SELECT * FROM log");
run(db,"VACUUM");
run(db,"CREATE INDEX ta ON t(a); ANALYZE; PRAGMA optimize");
sqlite3_stmt*st;
sqlite3_prepare_v2(db,"SELECT ?, ?5, :nm, $x, @y, ?, 'a?b' -- ?\n , ?",-1,&st,0);
sqlite3_bind_int(st,1,42);sqlite3_bind_double(st,5,1.5);sqlite3_bind_text(st,6,"it's",-1,0);sqlite3_bind_blob(st,7,"\x01\xab",2,0);
sqlite3_bind_zeroblob(st,8,3);sqlite3_bind_double(st,9,1e100);
{char*e=sqlite3_expanded_sql(st);printf("EXP [%s]\n",e);sqlite3_free(e);}
sqlite3_step(st);sqlite3_finalize(st);
sqlite3_prepare_v2(db,"SELECT a FROM t",-1,&st,0);
run(db,"ALTER TABLE t ADD COLUMN c");
sqlite3_step(st);sqlite3_finalize(st);
printf("prof>0 %d\n",nprof>0);
sqlite3_trace(db,leg,0);
sqlite3_prepare_v2(db,"SELECT ?1 + ?",-1,&st,0);sqlite3_bind_int(st,1,7);sqlite3_step(st);sqlite3_finalize(st);
run(db,"INSERT INTO t VALUES(3,4,5)");
sqlite3_trace(db,0,0);
sqlite3_trace_v2(db,SQLITE_TRACE_CLOSE,tr,0);
sqlite3_close(db);
return 0;}
