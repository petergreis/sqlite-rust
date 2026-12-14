/* Reference output for crates/sqlite3/tests/api_math.rs: build with the
** amalgamation and the math and percentile functions
**   gcc -DSQLITE_ENABLE_MATH_FUNCTIONS -DSQLITE_ENABLE_PERCENTILE -I<amal> api_math.c <amal>/sqlite3.c -lm
** and run from crates/sqlite3/tests/data/math; its output is
** tests/data/api_math.expected.
**
** Runs math.sql (one statement a line) on a new in-memory database. */
#include "sqlite3.h"
#include <stdio.h>
#include <string.h>

static int cb(void*p,int n,char**v,char**c){for(int i=0;i<n;i++)printf("%s%s",i?"|":"",v[i]?v[i]:"NULL");printf("\n");return 0;}
static void run(sqlite3*db,const char*s){char*e=0;printf("> %s\n",s);int rc=sqlite3_exec(db,s,cb,0,&e);if(rc)printf("ERR %d %s\n",sqlite3_extended_errcode(db),e);sqlite3_free(e);}

int main(void){
  sqlite3*db;sqlite3_open(":memory:",&db);
  printf("## math.sql\n");
  FILE*f=fopen("math.sql","r");char line[100000];
  while(fgets(line,sizeof line,f)){size_t n=strlen(line);while(n&&(line[n-1]=='\n'||line[n-1]==';'))line[--n]=0;if(!n)continue;run(db,line);}
  fclose(f);sqlite3_close(db);
  return 0;
}
