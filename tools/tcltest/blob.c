/* The incremental blob API for the harness (test_blob.c, test1.c's
** sqlite3_blob_reopen, and tclsqlite's "db incrblob" channels, whose
** reading, writing and seeking harness.tcl does over these requests).
** Included by server.c; the port's twin is in crates/tcltest/src/lib.rs.
**
**   blob_open DB ZDB TABLE COLUMN ROWID FLAGS -> ok RC HANDLE
**   blob_close B         -> ok RC
**   blob_bytes B         -> ok N
**   blob_read B OFF N    -> ok RC DATA
**   blob_write B OFF DATA N -> ok RC
**   blob_reopen B ROWID  -> ok RC
*/
static sqlite3_blob **aBlob = 0;
static int nBlob = 1;
static int nBlobAlloc = 0;

static sqlite3_blob *getblob(Frame *f, int i){
  int h = atoi(f->z[i]);
  return (h>0 && h<nBlob) ? aBlob[h] : 0;
}

static int blobRequest(const char *c, Frame *f, Frame *o){
  if( !strcmp(c,"blob_open") ){
    sqlite3_blob *p = 0; int h = 0, rc;
    if( f->len[3]==0 ){
      rc = SQLITE_MISUSE;            /* no table: the library would crash */
    }else{
      rc = sqlite3_blob_open(getdb(f,1), f->z[2], f->z[3], f->z[4],
                             atoll(f->z[5]), atoi(f->z[6]), &p);
    }
    if( p ){
      if( nBlob>=nBlobAlloc ){
        nBlobAlloc = nBlobAlloc ? nBlobAlloc*2 : 64;
        aBlob = realloc(aBlob, nBlobAlloc*sizeof(aBlob[0]));
      }
      h = nBlob++; aBlob[h] = p;
    }
    fr_str(o,"ok"); fr_int(o,rc); fr_int(o,h);
  }else if( !strcmp(c,"blob_close") ){
    int h = atoi(f->z[1]);
    int rc = sqlite3_blob_close(getblob(f,1));
    if( h>0 && h<nBlob ) aBlob[h] = 0;
    fr_str(o,"ok"); fr_int(o,rc);
  }else if( !strcmp(c,"blob_bytes") ){
    fr_str(o,"ok"); fr_int(o, sqlite3_blob_bytes(getblob(f,1)));
  }else if( !strcmp(c,"blob_read") ){
    int n = atoi(f->z[3]);
    unsigned char *z = n>0 ? malloc(n) : 0;
    int rc = sqlite3_blob_read(getblob(f,1), z, n, atoi(f->z[2]));
    fr_str(o,"ok"); fr_int(o,rc);
    fr_add(o, z, rc==SQLITE_OK && n>0 ? n : 0);
    free(z);
  }else if( !strcmp(c,"blob_write") ){
    int n = atoi(f->z[4]);
    unsigned char *z = calloc(n>f->len[3] ? n : f->len[3] + 1, 1);
    memcpy(z, f->z[3], f->len[3]);
    int rc = sqlite3_blob_write(getblob(f,1), z, n, atoi(f->z[2]));
    free(z);
    fr_str(o,"ok"); fr_int(o,rc);
  }else if( !strcmp(c,"blob_reopen") ){
    fr_str(o,"ok"); fr_int(o, sqlite3_blob_reopen(getblob(f,1), atoll(f->z[2])));
  }else{
    return 0;
  }
  return 1;
}
