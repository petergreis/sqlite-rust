/* Reference output for crates/sqlite3/tests/os_kv.rs: build with the
** amalgamation and the key-value VFS
**   gcc -DSQLITE_OS_KV_OPTIONAL -I<amal> os_kv.c <amal>/sqlite3.c -lm
** and run in an empty directory; its output is tests/data/os_kv.expected.
**
** Runs SQL on the "local" and "session" kvvfs databases and lists the
** records (the files "kvvfs-*") after each step. */
#include "sqlite3.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <dirent.h>

static int cb(void*p,int n,char**v,char**c){(void)p;(void)c;for(int i=0;i<n;i++)printf("%s%s",i?"|":"",v[i]?v[i]:"NULL");printf("\n");return 0;}
static void run(sqlite3*db,const char*s){char*e=0;printf("> %s\n",s);int rc=sqlite3_exec(db,s,cb,0,&e);if(rc)printf("ERR %d %s\n",sqlite3_extended_errcode(db),e);sqlite3_free(e);}
static int cmp(const void*a,const void*b){return strcmp(*(char*const*)a,*(char*const*)b);}

/* The records: name, size and (up to 200 bytes of) content. */
static void dump(void){
  DIR*d=opendir(".");struct dirent*e;char*a[10000];int n=0;
  while((e=readdir(d))){if(!strncmp(e->d_name,"kvvfs-",6)&&n<10000)a[n++]=strdup(e->d_name);}
  closedir(d);qsort(a,n,sizeof a[0],cmp);
  printf("## records\n");
  for(int i=0;i<n;i++){
    FILE*f=fopen(a[i],"rb");char buf[200001];size_t m=fread(buf,1,200000,f);fclose(f);buf[m]=0;
    printf("%s %zu %.200s\n",a[i],m,buf);free(a[i]);
  }
}

static sqlite3*open_kv(const char*uri){
  sqlite3*db=0;
  int rc=sqlite3_open_v2(uri,&db,SQLITE_OPEN_READWRITE|SQLITE_OPEN_CREATE|SQLITE_OPEN_URI,0);
  printf("open %s: %d\n",uri,rc);
  return db;
}

int main(void){
  sqlite3*db=open_kv("file:local?vfs=kvvfs");
  run(db,"CREATE TABLE t1(a INTEGER PRIMARY KEY, b TEXT, c BLOB)");
  dump();
  run(db,"INSERT INTO t1 VALUES(1,'one',zeroblob(10)),(2,'two',x'00010203000000ff'),(3,printf('%.*c',3000,'x'),zeroblob(5000))");
  run(db,"SELECT a, length(b), hex(c) FROM t1 WHERE a<3");
  dump();
  run(db,"BEGIN; UPDATE t1 SET b='changed' WHERE a=1; DELETE FROM t1 WHERE a=3;");
  run(db,"SELECT a, b FROM t1");
  run(db,"ROLLBACK");
  run(db,"SELECT a, length(b) FROM t1");
  dump();
  run(db,"CREATE TEMP TABLE tt(x); INSERT INTO tt VALUES(42); SELECT * FROM tt");
  run(db,"PRAGMA journal_mode");
  run(db,"PRAGMA journal_mode=WAL");
  run(db,"DELETE FROM t1 WHERE a=3; VACUUM");
  run(db,"PRAGMA page_count; PRAGMA integrity_check");
  dump();
  sqlite3_close(db);

  db=open_kv("file:session?vfs=kvvfs");
  run(db,"PRAGMA page_size=1024; CREATE TABLE s(x); INSERT INTO s VALUES('session data')");
  run(db,"SELECT * FROM s");
  dump();
  sqlite3_close(db);

  db=open_kv("file:other?vfs=kvvfs");
  run(db,"SELECT 1");
  sqlite3_close(db);

  db=open_kv("file:local?vfs=kvvfs");
  run(db,"SELECT a, b, hex(c) FROM t1 WHERE a<3");
  run(db,"DROP TABLE t1; PRAGMA page_count");
  dump();
  sqlite3_close(db);
  return 0;
}
