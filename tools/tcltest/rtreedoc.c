/* The r-tree callbacks of testfixture's register_box_geom and
** register_box_query (ext/rtree/test_rtreedoc.c), with their TCL scripts
** called back over the pipe.  Included by server.c after rtreegeom.c;
** crates/tcltest/src/rtreedoc.rs is the port's twin.
**
**   boxgeom DB ID    register "box" (the TCL side keeps the script as ID)
**   boxquery DB ID   register "qbox"
**
** [::harness_box_geom ID NAME PARAMS COORDS] answers E (an error), Z
** ("zero"), U SCRIPT ("user"), I ("user_is_zero") or 0 (nothing);
** [::harness_box_query ID ARG] answers E, or WITHIN SCORE; a "user" script
** runs, with [::harness_box_deluser SCRIPT], when the query is done.  The
** doubles go as text ("%!.17g").  (The pointers the scripts are given are
** names: the context's is "ptr:ctx" and its ID, the geometry's
** "ptr:geom".)
*/

static void rtdocAppendDoubles(sqlite3_str *s, const double *a, int n){
  int i;
  for(i=0; i<n; i++) sqlite3_str_appendf(s, "%s%!.17g", i ? " " : "", a[i]);
}

/* Send a "tcl call" and wait for the reply; the reply's text (or 0 for
** an error), to be freed. */
static char *rtdocCall(Frame *o){
  Frame r = {0};
  char *z = 0;
  send(o); fr_free(o);
  if( serve(&r) && r.n>1 && strcmp(r.z[0],"ret")==0 ){
    z = sqlite3_mprintf("%.*s", r.len[1]-1, r.z[1]+1);
  }
  fr_free(&r);
  return z;
}

static void rtdocDelUser(void *p){
  Frame o = {0};
  fr_str(&o,"tcl"); fr_str(&o,"call"); fr_str(&o,"::harness_box_deluser"); fr_str(&o,(char*)p);
  sqlite3_free(rtdocCall(&o));
  sqlite3_free(p);
}

/* invokeTclGeomCb */
static int rtdocGeomCb(const char *zName, sqlite3_rtree_geometry *p, int nCoord, sqlite3_rtree_dbl *aCoord){
  int rc = SQLITE_OK;
  Frame o = {0};
  sqlite3_str *s;
  char *z, *zRes;
  fr_str(&o,"tcl"); fr_str(&o,"call"); fr_str(&o,"::harness_box_geom");
  fr_int(&o,(long long)(intptr_t)p->pContext); fr_str(&o,zName);
  s = sqlite3_str_new(0); rtdocAppendDoubles(s, p->aParam, p->nParam);
  z = sqlite3_str_finish(s); fr_str(&o, z ? z : ""); sqlite3_free(z);
  s = sqlite3_str_new(0); rtdocAppendDoubles(s, aCoord, nCoord);
  z = sqlite3_str_finish(s); fr_str(&o, z ? z : ""); sqlite3_free(z);
  zRes = rtdocCall(&o);
  if( zRes==0 || zRes[0]=='E' ){
    rc = SQLITE_ERROR;
  }else if( zRes[0]=='Z' ){
    p->aParam[0] = 0.0;
    p->nParam = 1;
  }else if( zRes[0]=='U' ){
    if( p->pUser || p->xDelUser ){
      rc = SQLITE_ERROR;
    }else{
      p->pUser = sqlite3_mprintf("%s", zRes+1);
      p->xDelUser = rtdocDelUser;
    }
  }else if( zRes[0]=='I' ){
    if( p->pUser || p->xDelUser ) rc = SQLITE_ERROR;
  }
  sqlite3_free(zRes);
  return rc;
}

/* box_geom */
static int rtdocBoxGeom(sqlite3_rtree_geometry *p, int nCoord, sqlite3_rtree_dbl *aCoord, int *pRes){
  int ii;
  if( p->nParam!=nCoord ){
    rtdocGeomCb("box", p, nCoord, aCoord);
    return SQLITE_ERROR;
  }
  if( rtdocGeomCb("box", p, nCoord, aCoord) ) return SQLITE_ERROR;
  for(ii=0; ii<nCoord; ii+=2){
    if( aCoord[ii]>p->aParam[ii+1] || aCoord[ii+1]<p->aParam[ii] ){
      *pRes = 0;
      return SQLITE_OK;
    }
  }
  *pRes = 1;
  return SQLITE_OK;
}

/* box_query */
static int rtdocBoxQuery(sqlite3_rtree_query_info *pInfo){
  static const char *azParentWithin[] = {"not", "partly", "fully"};
  Frame o = {0};
  sqlite3_str *s = sqlite3_str_new(0);
  char *z, *zRes;
  int ii, rc = SQLITE_OK;
  sqlite3_str_appendf(s, "aParam {");
  rtdocAppendDoubles(s, pInfo->aParam, pInfo->nParam);
  sqlite3_str_appendf(s, "} aCoord {");
  rtdocAppendDoubles(s, pInfo->aCoord, pInfo->nCoord);
  sqlite3_str_appendf(s, "} anQueue {");
  for(ii=0; ii<=pInfo->mxLevel; ii++){
    sqlite3_str_appendf(s, "%s%d", ii ? " " : "", (int)pInfo->anQueue[ii]);
  }
  sqlite3_str_appendf(s, "} iLevel %d mxLevel %d iRowid %lld rParentScore %!.17g eParentWithin %s",
      pInfo->iLevel, pInfo->mxLevel, pInfo->iRowid, pInfo->rParentScore,
      azParentWithin[pInfo->eParentWithin]);
  z = sqlite3_str_finish(s);
  fr_str(&o,"tcl"); fr_str(&o,"call"); fr_str(&o,"::harness_box_query");
  fr_int(&o,(long long)(intptr_t)pInfo->pContext); fr_str(&o, z ? z : "");
  sqlite3_free(z);
  zRes = rtdocCall(&o);
  if( zRes==0 || zRes[0]=='E' ){
    rc = SQLITE_ERROR;
  }else{
    pInfo->eParentWithin = atoi(zRes);
    pInfo->rScore = strtod(strchr(zRes,' ')+1, 0);
  }
  sqlite3_free(zRes);
  return rc;
}
