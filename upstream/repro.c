/*
** Reproduction for the sqlite3_snprintf() bug described in README.md.
**
** Build against an amalgamation:
**
**     cc -o repro repro.c sqlite3.c -lm
**
** With SQLite 3.54.1 as released, each line shows a NUL byte (\0) inside
** the output and a strlen() shorter than expected.  With the patch, the
** output is the expected text.
*/
#include <stdio.h>
#include <string.h>
#include "sqlite3.h"

static void show(const char *label, const char *buf, int n, const char *zExpect){
  int i;
  printf("%-30s \"", label);
  for(i=0; i<n; i++){
    if( buf[i]==0 ) printf("\\0"); else putchar(buf[i]);
  }
  printf("\"  strlen=%d  %s\n", (int)strlen(buf),
         strcmp(buf, zExpect)==0 ? "ok" : "WRONG");
}

int main(void){
  char buf[100];
  printf("SQLite %s\n", sqlite3_libversion());

  memset(buf, 'X', sizeof(buf));
  sqlite3_snprintf(5, buf, "<%19Gx", 0.0);
  show("snprintf(5, \"<%19Gx\", 0.0)", buf, 5, "<   ");

  memset(buf, 'X', sizeof(buf));
  sqlite3_snprintf(20, buf, "x%14.7Gx", 6.562921e-319);
  show("snprintf(20, \"x%14.7Gx\", ...)", buf, 20, "x 6.562921E-319x");

  memset(buf, 'X', sizeof(buf));
  sqlite3_snprintf(10, buf, "%-8.2fy", 1.5);
  show("snprintf(10, \"%-8.2fy\", 1.5)", buf, 10, "1.50    y");
  return 0;
}
