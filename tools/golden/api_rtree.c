/* Reference output for crates/sqlite3/tests/api_rtree.rs: build with the
** amalgamation, R-Tree and Geopoly
**   gcc -DSQLITE_ENABLE_RTREE -DSQLITE_ENABLE_GEOPOLY -I<amal> api_rtree.c \
**       <amal>/sqlite3.c -lm
** and run from crates/sqlite3/tests/data/rtree; its output is
** tests/data/api_rtree.expected.
**
** Runs the SQL scripts in that folder (one statement a line), then tests
** a geometry callback and a query callback. */
#include "sqlite3.h"
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include <math.h>

static int cb(void*p,int n,char**v,char**c){for(int i=0;i<n;i++)printf("%s%s",i?"|":"",v[i]?v[i]:"NULL");printf("\n");return 0;}
static void run(sqlite3*db,const char*s){char*e=0;printf("> %s\n",s);int rc=sqlite3_exec(db,s,cb,0,&e);if(rc)printf("ERR %d %s\n",sqlite3_extended_errcode(db),e);sqlite3_free(e);}

static void script(const char*name){
  sqlite3*db;sqlite3_open(":memory:",&db);
  printf("## %s\n",name);
  FILE*f=fopen(name,"r");char line[100000];
  while(fgets(line,sizeof line,f)){size_t n=strlen(line);while(n&&(line[n-1]=='\n'||line[n-1]==';'))line[--n]=0;if(!n)continue;run(db,line);}
  fclose(f);sqlite3_close(db);
}

/* circle(x, y, r): boxes that overlap the circle. */
typedef struct { double x, y, r; int n; } Circle;
static int nGeom = 0;
static void delCircle(void*p){printf("del circle after %d calls\n",((Circle*)p)->n);free(p);}
static int circleGeom(sqlite3_rtree_geometry*p,int nCoord,sqlite3_rtree_dbl*a,int*pRes){
  nGeom++;
  if(p->pUser==0){
    if(p->nParam!=3) return SQLITE_ERROR;
    Circle*c=malloc(sizeof(Circle));c->x=p->aParam[0];c->y=p->aParam[1];c->r=p->aParam[2];c->n=0;
    if(c->r<0){free(c);return SQLITE_NOMEM;}
    p->pUser=c;p->xDelUser=delCircle;
  }
  Circle*c=p->pUser;c->n++;
  double dx = c->x<a[0]?a[0]-c->x:(c->x>a[1]?c->x-a[1]:0);
  double dy = c->y<a[2]?a[2]-c->y:(c->y>a[3]?c->y-a[3]:0);
  *pRes = dx*dx+dy*dy <= c->r*c->r;
  return SQLITE_OK;
}

/* near(x, y, r): as circle, scored by distance, and FULLY_WITHIN when the
** whole box is in the circle. */
static int nQuery = 0;
static int nearQuery(sqlite3_rtree_query_info*p){
  nQuery++;
  if(p->nParam!=3) return SQLITE_ERROR;
  double x=p->aParam[0],y=p->aParam[1],r=p->aParam[2];
  double*a=p->aCoord;
  double dx = x<a[0]?a[0]-x:(x>a[1]?x-a[1]:0);
  double dy = y<a[2]?a[2]-y:(y>a[3]?y-a[3]:0);
  double fx = fmax(fabs(a[0]-x),fabs(a[1]-x)), fy = fmax(fabs(a[2]-y),fabs(a[3]-y));
  if(dx*dx+dy*dy > r*r){ p->eWithin = NOT_WITHIN; }
  else if(fx*fx+fy*fy <= r*r){ p->eWithin = FULLY_WITHIN; }
  else p->eWithin = PARTLY_WITHIN;
  if(p->eParentWithin==FULLY_WITHIN && p->eWithin!=NOT_WITHIN) p->eWithin = FULLY_WITHIN;
  p->rScore = p->iLevel==0 ? dx*dx+dy*dy : p->iLevel*0.001 + dx*dx+dy*dy;
  if(p->iLevel==0 && p->iRowid==13 && x==999) return SQLITE_ABORT;
  return SQLITE_OK;
}

int main(void){
  script("basic.sql");
  script("split.sql");
  script("types.sql");
  script("geopoly.sql");
  printf("## callbacks\n");
  sqlite3*db;sqlite3_open(":memory:",&db);
  printf("geom %d\n",sqlite3_rtree_geometry_callback(db,"circle",circleGeom,0));
  printf("query %d\n",sqlite3_rtree_query_callback(db,"near",nearQuery,0,0));
  run(db,"CREATE VIRTUAL TABLE r USING rtree(id, x0, x1, y0, y1)");
  run(db,"WITH RECURSIVE c(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM c WHERE i<400) INSERT INTO r SELECT i, (i*37)%100, (i*37)%100 + (i%3), (i*91)%100, (i*91)%100 + (i%5) FROM c");
  run(db,"SELECT group_concat(id) FROM (SELECT id FROM r WHERE id MATCH circle(50, 50, 6) ORDER BY id)");
  printf("geom calls %d\n",nGeom);
  run(db,"SELECT count(*) FROM r WHERE id MATCH circle(50, 50, 6) AND x0 > 50");
  run(db,"SELECT count(*) FROM r WHERE x1 MATCH circle(10, 10, 20)");
  run(db,"SELECT id FROM r WHERE id MATCH circle(1, 2)");
  run(db,"SELECT id FROM r WHERE id MATCH circle(1, 2, -1)");
  run(db,"SELECT id FROM r WHERE id MATCH 5");
  run(db,"SELECT id FROM r WHERE id MATCH near(1, 2, 3, 4)");
  run(db,"SELECT typeof(circle(1,2,3)), quote(circle(1,2,3))");
  run(db,"SELECT id, x0, y0 FROM r WHERE id MATCH near(30, 30, 8)");
  printf("query calls %d\n",nQuery);
  run(db,"SELECT id FROM r WHERE id MATCH near(30, 30, 8) LIMIT 5");
  run(db,"SELECT id FROM r WHERE id MATCH near(999, 999, 2000)");
  run(db,"SELECT count(*) FROM r WHERE id MATCH near(30, 30, 8) AND id MATCH circle(31, 31, 4)");
  run(db,"SELECT id FROM r WHERE id MATCH near(60, 20, 5) AND y1 < 21");
  sqlite3_close(db);
  return 0;
}
