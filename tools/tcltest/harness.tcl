# The TCL test harness of the port (see README.md).
#
#   tclsh harness.tcl SERVER LOGFILE TESTFILE
#
# Runs an original SQLite test file with plain tclsh.  The `sqlite3`
# command and the testfixture commands the tests use are emulated here; the
# emulation sends each call of the SQLite API to SERVER (a process built on
# the C library, see server.c) over a pipe.  The server logs every request
# and reply in LOGFILE, which the port's tests replay.
#
# This file follows tclsqlite.c (the `sqlite3` command and its database
# commands) closely, so the server sees the same calls the real
# testfixture would make.

lassign $argv ::H(server) ::H(log) ::H(testfile)
set argv {}

# ---------------------------------------------------------------------------
# The connection to the server
# ---------------------------------------------------------------------------

namespace eval ::srv {
  variable chan [open [list | $::H(server) $::H(log)] r+]
  fconfigure $chan -translation binary -buffering full

  # Text to the UTF-8 bytes the server works with, and back.
  proc u8 {s} { encoding convertto utf-8 $s }
  proc fromu8 {b} { encoding convertfrom utf-8 $b }
  # Tcl_GetByteArrayFromObj
  proc tobytes {v} { binary format a* $v }

  proc send {fields} {
    variable chan
    set s "[llength $fields]\n"
    foreach f $fields { append s "[string length $f]\n" $f }
    puts -nonewline $chan $s
    flush $chan
  }
  proc recv {} {
    variable chan
    if {[gets $chan n] < 0} { error "harness: server gone" }
    set r {}
    for {set i 0} {$i < $n} {incr i} {
      gets $chan len
      lappend r [read $chan $len]
    }
    return $r
  }

  # Send a request; answer the server's calls back (SQL functions,
  # collations) until its reply comes.
  proc call {args} {
    send $args
    while 1 {
      set r [recv]
      switch -- [lindex $r 0] {
        call    { callback_func $r }
        cmp     { callback_cmp $r }
        auth    { callback_auth $r }
        vfs     { callback_vfs $r }
        vt      { callback_vt $r }
        tcl     { callback_tcl $r }
        default { return $r }
      }
    }
  }

  # A value from the server: its type (null, int, real, text, blob) and its
  # TCL value.
  proc value {v} {
    set t [string index $v 0]
    set p [string range $v 1 end]
    switch -- $t {
      n { return [list null {}] }
      i { return [list int [expr {wide($p)}]] }
      r { binary scan $p q d; return [list real $d] }
      t { return [list text [fromu8 $p]] }
      default { return [list blob $p] }
    }
  }

  # The SQLite type tclsqlite gives a TCL value (bindings and function
  # results): the type of its internal representation.
  proc objtype {v} {
    set r [tcl::unsupported::representation $v]
    regexp {^value is a (\S+)} $r -> t
    if {$t eq "pure"} { set t string }
    if {$t eq "bytearray" && [string match "*no string representation*" $r]} {
      return blob
    }
    switch -- $t {
      int - wideInt - boolean - booleanString { return int }
      double { return real }
      default { return text }
    }
  }
  proc encode {type v} {
    switch -- $type {
      null { return n }
      int  { return "i[expr {wide($v)}]" }
      real { return "r[binary format q $v]" }
      blob { return "b$v" }
      default { return "t[u8 $v]" }
    }
  }
}

# ---------------------------------------------------------------------------
# Database commands (tclsqlite.c)
# ---------------------------------------------------------------------------

namespace eval ::db {
  variable nextfn 0
  # DB(name,h) handle, DB(name,null) nullvalue; FN(id) script, FNT(id)
  # return type.
}

proc ::srv::callback_func {r} {
  set id [lindex $r 1]
  set cmd $::db::FN($id)
  set name $::db::FNDB($id)
  foreach a [lrange $r 2 end] {
    lassign [value $a] t v
    if {$t eq "null"} { set v $::db::DB($name,null) }
    lappend cmd $v
  }
  if {[catch {uplevel #0 $cmd} res]} {
    send [list reterr [u8 $res]]
    return
  }
  set t $::db::FNT($id)
  if {$t eq "any"} { set t [objtype $res] }
  switch -- $t {
    integer { set t int }
    real    { set t real }
    blob    { set t blob }
    text    { set t text }
  }
  if {$t eq "int" && ![string is wideinteger -strict $res]} { set t text }
  if {$t eq "real" && ![string is double -strict $res]} { set t text }
  send [list ret [encode $t $res]]
}
# tclsqlite's auth_callback: the script gets the action's name and four
# texts, and answers SQLITE_OK, SQLITE_DENY or SQLITE_IGNORE.
set ::srv::AUTHNAMES {
  SQLITE_COPY SQLITE_CREATE_INDEX SQLITE_CREATE_TABLE SQLITE_CREATE_TEMP_INDEX
  SQLITE_CREATE_TEMP_TABLE SQLITE_CREATE_TEMP_TRIGGER SQLITE_CREATE_TEMP_VIEW
  SQLITE_CREATE_TRIGGER SQLITE_CREATE_VIEW SQLITE_DELETE SQLITE_DROP_INDEX
  SQLITE_DROP_TABLE SQLITE_DROP_TEMP_INDEX SQLITE_DROP_TEMP_TABLE
  SQLITE_DROP_TEMP_TRIGGER SQLITE_DROP_TEMP_VIEW SQLITE_DROP_TRIGGER
  SQLITE_DROP_VIEW SQLITE_INSERT SQLITE_PRAGMA SQLITE_READ SQLITE_SELECT
  SQLITE_TRANSACTION SQLITE_UPDATE SQLITE_ATTACH SQLITE_DETACH
  SQLITE_ALTER_TABLE SQLITE_REINDEX SQLITE_ANALYZE SQLITE_CREATE_VTABLE
  SQLITE_DROP_VTABLE SQLITE_FUNCTION SQLITE_SAVEPOINT SQLITE_RECURSIVE
}
proc ::srv::callback_auth {r} {
  set id [lindex $r 1]
  set cmd $::db::FN($id)
  lappend cmd [lindex $::srv::AUTHNAMES [lindex $r 2]]
  foreach a [lrange $r 3 6] { lappend cmd [fromu8 [string range $a 1 end]] }
  if {[catch {uplevel #0 $cmd} res]} { set res SQLITE_DENY }
  switch -- $res {
    SQLITE_OK     { set rc 0 }
    SQLITE_DENY   { set rc 1 }
    SQLITE_IGNORE { set rc 2 }
    default       { set rc 999 }
  }
  send [list ret "i$rc"]
}
proc ::srv::callback_cmp {r} {
  set id [lindex $r 1]
  set a [fromu8 [string range [lindex $r 2] 1 end]]
  set b [fromu8 [string range [lindex $r 3] 1 end]]
  if {[catch {uplevel #0 [list {*}$::db::FN($id) $a $b]} res]} { set res 0 }
  if {![string is integer -strict $res]} { set res 0 }
  send [list ret "i$res"]
}

proc sqlite3 {args} {
  switch -- [lindex $args 0] {
    -version   { return 3.54.1 }
    -sourceid  { return {harness} }
    -has-codec { return 0 }
  }
  set name [lindex $args 0]
  set file [lindex $args 1]
  set flags [expr {0x02 | 0x04 | 0x8000}]  ;# READWRITE CREATE FULLMUTEX...
  set flags [expr {0x02 | 0x04}]
  set vfs {}
  foreach {o v} [lrange $args 2 end] {
    switch -- $o {
      -vfs { set vfs $v }
      -readonly { if {$v} { set flags [expr {($flags & ~6) | 1}] } }
      -create { if {!$v} { set flags [expr {$flags & ~4}] } }
      -uri { if {$v} { set flags [expr {$flags | 0x40}] } }
      -nofollow { if {$v} { set flags [expr {$flags | 0x01000000}] } }
      -nomutex - -fullmutex - -key {}
      default { error "unknown option: $o" }
    }
  }
  catch {$name close}
  set r [::srv::call open [::srv::u8 $file] $flags $vfs]
  if {[lindex $r 0] ne "ok"} {
    error [::srv::fromu8 [lindex $r 2]]
  }
  set ::db::DB($name,h) [lindex $r 1]
  set ::db::DB($name,null) {}
  set ::db::DB($name,uri) [expr {$flags & 0x40}]
  proc ::$name {args} "::db::cmd [list $name] {*}\$args"
  return {}
}

# The handle of database command $name.
proc ::db::h {name} { return $::db::DB($name,h) }

proc ::db::errmsg {name} {
  set r [::srv::call dbinfo [h $name]]
  return [::srv::fromu8 [lindex $r 3]]
}

# dbPrepareAndBind: the next statement of *sql (bound from the variables
# of the caller of the database command, LEVEL), or "" at the end.
proc ::db::prepare {name sqlvar level} {
  upvar 1 $sqlvar sql
  while 1 {
    set b [::srv::u8 $sql]
    if {$b eq ""} { return {} }
    set r [::srv::call prepare [h $name] $b]
    if {[lindex $r 0] ne "ok"} {
      return -code error [::srv::fromu8 [lindex $r 2]]
    }
    set st [lindex $r 1]
    set sql [::srv::fromu8 [lindex $r 2]]
    if {$st == 0} {
      if {[string trim $sql] eq "" || $b eq [::srv::u8 $sql]} { return {} }
      continue
    }
    set np [lindex $r 3]
    set params [lrange $r 4 [expr {3 + $np}]]
    set cols {}
    foreach c [lrange $r [expr {4 + $np}] end] { lappend cols [::srv::fromu8 $c] }
    set i 0
    foreach p $params {
      incr i
      set p [::srv::fromu8 $p]
      set c [string index $p 0]
      if {$c ne "\$" && $c ne ":" && $c ne "@"} continue
      set var [string range $p 1 end]
      if {[uplevel #$level [list info exists $var]]} {
        upvar #$level $var v
        set t [::srv::objtype $v]
        if {$c eq "@"} { set t blob }
        ::srv::call bind $st $i [::srv::encode $t $v]
      } else {
        ::srv::call bind $st $i n
      }
    }
    return [list $st $cols]
  }
}

proc ::db::finalize {name st} {
  ::srv::call finalize $st
}

# Step a statement: a list of TCL values (with the nullvalue), or "done";
# an error after resetting it, as dbEvalStep does.
proc ::db::step {name st {typesvar ""}} {
  set r [::srv::call step $st]
  if {[lindex $r 0] eq "row"} {
    set vals {}
    set types {}
    foreach v [lrange $r 1 end] {
      lassign [::srv::value $v] t x
      if {$t eq "null"} { set x $::db::DB($name,null) }
      lappend vals $x
      lappend types $t
    }
    if {$typesvar ne ""} { upvar 1 $typesvar tv; set tv $types }
    return [list row $vals]
  }
  set rc [lindex $r 1]
  if {$rc == 101} { return done }
  ::srv::call reset $st
  set msg [errmsg $name]
  ::srv::call finalize $st
  return -code error $msg
}

proc ::db::eval {name level args} {
  set nulls 1
  if {[lindex $args 0] eq "-withoutnulls"} {
    set nulls 0
    set args [lrange $args 1 end]
  }
  set sql [lindex $args 0]
  set arr {}
  set script {}
  if {[llength $args] == 2} {
    set script [lindex $args 1]
  } elseif {[llength $args] == 3} {
    set arr [lindex $args 1]
    set script [lindex $args 2]
  }
  set result {}
  while 1 {
    set p [prepare $name sql $level]
    if {$p eq ""} break
    lassign $p st cols
    if {$arr ne ""} {
      uplevel #$level [list unset -nocomplain $arr]
      uplevel #$level [list set ${arr}(*) $cols]
    }
    set brk 0
    while 1 {
      set s [step $name $st types]
      if {$s eq "done"} break
      set vals [lindex $s 1]
      if {[llength $args] == 1} {
        lappend result {*}$vals
        continue
      }
      foreach c $cols v $vals t $types {
        if {$arr ne ""} { set vn ${arr}($c) } else { set vn $c }
        if {$t eq "null" && !$nulls} {
          uplevel #$level [list unset -nocomplain $vn]
        } else {
          uplevel #$level [list set $vn $v]
        }
      }
      set code [catch {uplevel #$level $script} res]
      if {$code == 3} { set brk 1; break }
      if {$code == 4 || $code == 0} continue
      finalize $name $st
      return -code $code $res
    }
    if {$brk} {
      finalize $name $st
      break
    }
    set r [finalize $name $st]
    if {[lindex $r 1] != 0} {
      return -code error [errmsg $name]
    }
  }
  return $result
}

# The subcommands of tclsqlite's database command, which accepts any
# unique prefix of one (Tcl_GetIndexFromObj).
set ::db::SUBS {
  authorizer backup bind_fallback busy cache changes close collate
  collation_needed commit_hook complete config copy deserialize
  enable_load_extension errorcode erroroffset eval exists format function
  incrblob interrupt last_insert_rowid nullvalue onecolumn preupdate profile
  progress rekey restore rollback_hook serialize status timeout
  total_changes trace trace_v2 transaction unlock_notify update_hook version
  wal_hook
}
proc ::db::cmd {name sub args} {
  set level [expr {[info level] - 2}]
  set h [h $name]
  if {[lsearch -exact $::db::SUBS $sub] < 0} {
    set m [lsearch -all -inline -glob $::db::SUBS [string map {* \\* ? \\? [ \\[} $sub]*]
    if {[llength $m] == 1} { set sub [lindex $m 0] }
  }
  switch -- $sub {
    eval {
      return [uplevel 1 [list ::db::eval $name $level {*}$args]]
    }
    one - onecolumn {
      set sql [lindex $args 0]
      set p [prepare $name sql $level]
      if {$p eq ""} { return {} }
      lassign $p st
      set s [step $name $st]
      finalize $name $st
      if {$s eq "done"} { return {} }
      return [lindex $s 1 0]
    }
    exists {
      set sql [lindex $args 0]
      set p [prepare $name sql $level]
      if {$p eq ""} { return 0 }
      lassign $p st
      set s [step $name $st]
      finalize $name $st
      return [expr {$s ne "done"}]
    }
    close {
      ::srv::call close $h
      unset ::db::DB($name,h)
      rename ::$name {}
      return {}
    }
    serialize {
      if {[llength $args] > 1} { error "wrong # args: should be \"$name serialize ?DATABASE?\"" }
      set schema [expr {[llength $args] ? [lindex $args 0] : "main"}]
      return [lindex [::srv::call serialize $h [::srv::u8 $schema]] 1]
    }
    deserialize {
      if {[llength $args] < 1} {
        error "wrong # args: should be \"$name deserialize ?DATABASE? VALUE\""
      }
      set schema ""; set mx 0; set ro 0
      set n [llength $args]
      for {set i 0} {$i < $n - 1} {incr i} {
        set z [lindex $args $i]
        if {$z eq "-maxsize" && $i < $n - 2} {
          set mx [lindex $args [incr i]]
          if {![string is wideinteger -strict $mx]} { error "expected integer but got \"$mx\"" }
          continue
        }
        if {$z eq "-readonly" && $i < $n - 2} {
          set ro [lindex $args [incr i]]
          if {![string is boolean -strict $ro]} { error "expected boolean value but got \"$ro\"" }
          set ro [expr {$ro ? 1 : 0}]
          continue
        }
        if {$schema eq "" && $i == $n - 2 && [string index $z 0] ne "-"} {
          set schema $z
          continue
        }
        error "unknown option: $z"
      }
      set data [lindex $args end]
      set r [::srv::call deserialize $h [::srv::u8 $schema] [::srv::tobytes $data] $mx $ro]
      if {[lindex $r 1] != 0} { error "unable to set MEMDB content" }
      return {}
    }
    backup - restore {
      if {[llength $args] == 1} {
        set dbname main; set file [lindex $args 0]
      } elseif {[llength $args] == 2} {
        lassign $args dbname file
      } else {
        error "wrong # args: should be \"$name $sub ?DATABASE? FILENAME\""
      }
      set r [::srv::call db$sub $h [::srv::u8 $dbname] [::srv::u8 $file] \
          $::db::DB($name,uri)]
      if {[lindex $r 0] ne "ok"} { error [::srv::fromu8 [lindex $r 1]] }
      return {}
    }
    nullvalue {
      if {[llength $args]} { set ::db::DB($name,null) [lindex $args 0] }
      return $::db::DB($name,null)
    }
    changes        { return [lindex [::srv::call dbinfo $h] 4] }
    total_changes  { return [lindex [::srv::call dbinfo $h] 5] }
    last_insert_rowid { return [lindex [::srv::call dbinfo $h] 6] }
    errorcode      { return [lindex [::srv::call dbinfo $h] 2] }
    timeout        { ::srv::call busy_timeout $h [lindex $args 0]; return {} }
    cache          { return {} }
    interrupt      { ::srv::call interrupt $h; return {} }
    complete {
      return [lindex [::srv::call complete [::srv::u8 [lindex $args 0]]] 1]
    }
    version        { return 3.54.1 }
    function {
      set fname [lindex $args 0]
      set script [lindex $args end]
      set nArg -1
      set flags 1
      set rt any
      set opts [lrange $args 1 end-1]
      for {set i 0} {$i < [llength $opts]} {incr i} {
        switch -- [lindex $opts $i] {
          -argcount { set nArg [lindex $opts [incr i]] }
          -deterministic { set flags [expr {$flags | 0x800}] }
          -directonly { set flags [expr {$flags | 0x80000}] }
          -innocuous { set flags [expr {$flags | 0x200000}] }
          -returntype { set rt [lindex $opts [incr i]] }
          default { error "bad option \"[lindex $opts $i]\"" }
        }
      }
      set id [incr ::db::nextfn]
      set ::db::FN($id) $script
      set ::db::FNT($id) $rt
      set ::db::FNDB($id) $name
      set r [::srv::call function $h [::srv::u8 $fname] $nArg $flags $id]
      if {[lindex $r 1] != 0} { error [errmsg $name] }
      return {}
    }
    collate {
      lassign $args cname script
      set id [incr ::db::nextfn]
      set ::db::FN($id) $script
      ::srv::call collate $h [::srv::u8 $cname] $id
      return {}
    }
    transaction {
      set mode {}
      set script [lindex $args end]
      if {[llength $args] == 2} { set mode [lindex $args 0] }
      set auto [lindex [::srv::call dbinfo $h] 7]
      if {$auto} {
        uplevel 1 [list $name eval "BEGIN $mode"]
      } else {
        uplevel 1 [list $name eval "SAVEPOINT _tcl_transaction"]
      }
      set code [catch {uplevel 1 $script} res]
      if {$auto} {
        if {$code == 0 || $code == 2 || $code == 3 || $code == 4} {
          if {[catch {uplevel 1 [list $name eval COMMIT]} msg]} {
            catch {uplevel 1 [list $name eval ROLLBACK]}
            return -code error $msg
          }
        } else {
          catch {uplevel 1 [list $name eval ROLLBACK]}
        }
      } else {
        if {$code == 1} {
          catch {uplevel 1 [list $name eval "ROLLBACK TO _tcl_transaction; RELEASE _tcl_transaction"]}
        } else {
          uplevel 1 [list $name eval "RELEASE _tcl_transaction"]
        }
      }
      return -code $code $res
    }
    authorizer {
      if {[llength $args] == 0} {
        return [expr {[info exists ::db::DB($name,auth)] ? $::db::DB($name,auth) : ""}]
      }
      set script [lindex $args 0]
      set ::db::DB($name,auth) $script
      set id 0
      if {$script ne ""} {
        set id [incr ::db::nextfn]
        set ::db::FN($id) $script
      }
      ::srv::call authorizer $h $id
      return {}
    }
    status { return 0 }
    default {
      error "harness: unsupported database subcommand \"$sub\""
    }
  }
}

# ---------------------------------------------------------------------------
# Testfixture commands used by tester.tcl
# ---------------------------------------------------------------------------

foreach {k v} [list {*}{
8_3_names 0 allow_rowid_in_view 0 altertable 1 analyze 1 api_armor 0
atomicwrite 0 attach 1 auth 1 autoinc 1 autoindex 1 autoreset 1 autovacuum 1
between_opt 1 bloblit 1 builtin_test 1 carray 0 casesensitivelike 0 cast 1
check 1 columnmetadata 0 compileoption_diags 1 complete 1 compound 1
configslower 1.0 conflict 1 crashtest 0 cte 1 curdir 1 cursorhints 0
datetime 1 debug 0 decltype 1 default_autovacuum 0 default_ckptfullfsync 0
deprecated 1 deserialize 1 direct_read 1 dirsync 1 diskio 1 explain 1
fast_secure_delete 0 floatingpoint 1 foreignkey 1 fts3 0 fts3_unicode 0
fts4_deferred 1 fts5 1 geopoly 1 gettable 1 has_codec 0 hiddencolumns 0
icu 0 icu_collations 0 incrblob 1 integrityck 1 json1 1 legacyformat 0
lfs 1 like_match_blobs 1 like_opt 1 load_ext 0 localtime 1
lock_proxy_pragmas 0 lookaside 1 malloc_usable_size 0 mathlib 0 mem3 0
mem5 0 memdebug 0 memorydb 1 memorymanage 0 mergesort 1 mmap 1
multiplex_ext_overwrite 0 mutex 1 mutex_noop 0 normalize 0 null_trim 0
offset_sql_func 0 or_opt 1 ordered_set_aggregates 0 ordered_set_funcs 0
oversize_cell_check 0 pagecache_overflow_stats 1 pager_pragmas 1 pragma 1
prefer_proxy_locking 0 preupdate 0 progress 1 rbu 0 reindex 1 rowid32 0
rtree 1 rtree_int_only 0 scanstatus 0 schema_pragmas 1 schema_version 1
secure_delete 0 session 0 setlk_timeout 0 shared_cache 0 snapshot 0
sqllog 0 stat4 0 stmtvtab 0 subquery 1 tclvar 0 tempdb 1
thread_misuse_warnings 0 threadsafe 1 threadsafe1 1 threadsafe2 0 trace 1
trigger 1 truncate_opt 1 unlock_notify 0 update_delete_limit 0
uri_00_error 0 utf16 1 vacuum 1 view 1 vtab 1 wal 1 win32malloc 0
windowfunc 1 worker_threads 8 wsd 1 yytrackmaxstackdepth 0
}] { set ::sqlite_options($k) $v }

foreach c {
  sqlite3_test_control_pending_byte sqlite3_shutdown install_malloc_faultsim
  sqlite3_initialize sqlite3_soft_heap_limit64
  sqlite3_hard_heap_limit64 sqlite3_config_memstatus database_never_corrupt
  extra_schema_checks sqlite3_memdebug_settitle vfs_unlink_test
  sqlite3_memdebug_backtrace
  sqlite3_memdebug_log show_memstats unregister_devsim unregister_jt_vfs
  unregister_demovfs sqlite3_soft_heap_limit sqlite3_db_release_memory
  optimization_control database_may_be_corrupt sqlite3_db_config_lookaside
  sqlite3_config_lookaside sqlite3_config_pagecache breakpoint
  sqlite3_memdebug_fail sqlite3_memdebug_pending
} {
  proc $c {args} { return 0 }
}
proc sqlite3_connection_pointer {name} { return $::db::DB($name,h) }
proc sqlite3_memory_used {args} { return 0 }
proc sqlite3_memory_highwater {args} { return 0 }
proc sqlite3_status {args} { return {0 0 0} }
proc working_64bit_int {} { return 1 }
proc fpnum_compare {a b} { return 0 }
proc clang_sanitize_address {} { return 0 }
proc run_thread_tests {args} { return 0 }
set ::sqlite_open_file_count 0

array set ::cmdlinearg {
  soft-heap-limit 0 hard-heap-limit 0 maxerror 1000 malloctrace 0
  backtrace 10 binarylog 0 soak 0 file-retries 0 file-retry-delay 0
  start {} match {} verbose 1 output {} testdir {}
}
# The directory of tester.tcl: the test's own, unless TCLTEST_TESTDIR
# names it (tests of ext/ live elsewhere).
if {[info exists ::env(TCLTEST_TESTDIR)]} {
  set ::testdir [file normalize $::env(TCLTEST_TESTDIR)]
} else {
  set ::testdir [file normalize [file dirname $::H(testfile)]]
}
set ::cmdlinearg(TESTFIXTURE_HOME) $::testdir
set ::cmdlinearg(INFO_SCRIPT) [file normalize $::H(testfile)]
set ::argv0 [file normalize $::H(testfile)]

# Plain tclsh has no testfixture-specific `puts` behaviour to keep.
source [file join [file dirname [info script]] testapi.tcl]
# tester.tcl's start-up (skipped, as ::cmdlinearg is set): the test
# functions go in every connection.
autoinstall_test_functions
source $::testdir/tester.tcl

# Fault injection needs a testfixture; those tests are left out.
proc do_faultsim_test {args} {}
proc do_malloc_test {args} {}
proc do_ioerr_test {args} {}

proc save_prng_state {} { ::srv::call prng save; return {} }
proc restore_prng_state {} { ::srv::call prng restore; return {} }
proc sqlite3_extended_result_codes {db onoff} {
  ::srv::call xcodes [::db::h $db] [expr {$onoff ? 1 : 0}]
  return 0
}

# The name of each test goes to the server, so a difference found by the
# replay can be placed.
rename do_test ::harness_do_test
proc do_test {name args} {
  fix_testname name
  ::srv::call note [::srv::u8 $name]
  uplevel 1 [list ::harness_do_test $name {*}$args]
}

# ---------------------------------------------------------------------------
# File operations go through the server, so the log replays them.
# ---------------------------------------------------------------------------

proc do_delete_file {force args} {
  foreach f $args {
    if {[file isdirectory $f]} {
      file delete -force -- $f
    } else {
      ::srv::call fdelete [::srv::u8 $f]
    }
  }
}
proc do_copy_file {force from to} {
  ::srv::call fcopy [::srv::u8 $from] [::srv::u8 $to]
}

proc forcecopy {from to} { do_copy_file true $from $to }

# [file] subcommands that change files, and files that tests open and
# write with [open], go through the server.  A file opened for writing is
# sent whole to the server when it is closed.
rename ::file ::harness_file
proc ::file {sub args} {
  switch -- $sub {
    delete {
      set paths {}
      foreach a $args { if {$a ne "-force" && $a ne "--"} { lappend paths $a } }
      foreach p $paths {
        if {[::harness_file isdirectory $p]} {
          ::srv::call frmdir [::srv::u8 $p]
        } else {
          ::srv::call fdelete [::srv::u8 $p]
        }
      }
      return {}
    }
    copy - rename {
      set paths {}
      foreach a $args { if {$a ne "-force" && $a ne "--"} { lappend paths $a } }
      lassign $paths from to
      if {[::harness_file isdirectory $to]} { set to [::harness_file join $to [::harness_file tail $from]] }
      ::srv::call f$sub [::srv::u8 $from] [::srv::u8 $to]
      return {}
    }
    link {
      set paths {}
      foreach a $args { if {![string match -* $a]} { lappend paths $a } }
      if {[llength $paths] == 2} {
        lassign $paths link target
        if {[lindex [::srv::call flink [::srv::u8 $link] [::srv::u8 $target]] 1] ne "0"} {
          error "could not create new link \"$link\""
        }
        return $target
      }
      return [uplevel 1 [list ::harness_file link {*}$args]]
    }
    mkdir {
      foreach p $args { ::srv::call fmkdir [::srv::u8 $p] }
      return {}
    }
    default {
      return [uplevel 1 [list ::harness_file $sub {*}$args]]
    }
  }
}
# [exec ln -s TARGET LINK] makes a symbolic link: send it to the server so
# the replay makes it too.
rename ::exec ::harness_exec
proc ::exec {args} {
  if {[llength $args] == 4 && [lindex $args 0] eq "ln" && [lindex $args 1] eq "-s"} {
    lassign [lrange $args 2 3] target link
    if {[lindex [::srv::call flink [::srv::u8 $link] [::srv::u8 $target]] 1] ne "0"} {
      error "ln: failed to create symbolic link '$link'"
    }
    return {}
  }
  return [uplevel 1 [list ::harness_exec {*}$args]]
}
rename ::open ::harness_open
rename ::close ::harness_close
proc ::open {name {access r} args} {
  set ch [uplevel 1 [list ::harness_open $name $access {*}$args]]
  if {[string index $name 0] ne "|"
   && ([regexp {[wa+]} $access] || [regexp {WRONLY|RDWR|CREAT|APPEND|TRUNC} $access])} {
    set ::H(open,$ch) [::harness_file normalize $name]
  }
  return $ch
}
proc ::close {ch args} {
  set r [uplevel 1 [list ::harness_close $ch {*}$args]]
  if {[info exists ::H(open,$ch)]} {
    set path $::H(open,$ch)
    unset ::H(open,$ch)
    set f [::harness_open $path rb]
    set data [read $f]
    ::harness_close $f
    ::srv::call fput [::srv::u8 $path] $data
  }
  return $r
}

# [flush] of a file opened for writing: the server writes the same bytes
# (tests write a database and read it through the library while the
# channel stays open).
rename ::flush ::harness_flush
proc ::flush {ch} {
  set r [uplevel 1 [list ::harness_flush $ch]]
  if {[info exists ::H(open,$ch)]} {
    set f [::harness_open $::H(open,$ch) rb]
    set data [read $f]
    ::harness_close $f
    ::srv::call fput [::srv::u8 $::H(open,$ch)] $data
  }
  return $r
}

# [chan truncate] of a file opened for writing: the server truncates it
# too, so the replay sees the file shrink at the same moment.
rename ::chan ::harness_chan
proc ::chan {sub args} {
  set r [uplevel 1 [list ::harness_chan $sub {*}$args]]
  if {$sub eq "flush" && [info exists ::H(open,[lindex $args 0])]} {
    set path $::H(open,[lindex $args 0])
    set f [::harness_open $path rb]
    set data [read $f]
    ::harness_close $f
    ::srv::call fput [::srv::u8 $path] $data
  }
  if {$sub eq "truncate" && [info exists ::H(open,[lindex $args 0])]} {
    set ch [lindex $args 0]
    set n [expr {[llength $args] > 1 ? [lindex $args 1] : [tell $ch]}]
    ::srv::call ftruncate [::srv::u8 $::H(open,$ch)] $n
  }
  return $r
}

# test_hexio.c
proc hexio_read {file offset n} {
  set r [::srv::call fread [::srv::u8 $file] $offset $n]
  binary scan [lindex $r 1] H* hex
  return [string toupper $hex]
}
proc hexio_write {file offset hex} {
  set data [binary format H* $hex]
  ::srv::call fwrite [::srv::u8 $file] $offset $data
  return [string length $data]
}
proc hexio_get_int {args} {
  set little [expr {[llength $args] == 2}]
  set data [binary format H* [lindex $args end]]
  if {[string length $data] >= 4} {
    set data [string range $data 0 3]
  } else {
    set data "[string repeat \x00 [expr {4 - [string length $data]}]]$data"
  }
  if {$little} { binary scan $data i v } else { binary scan $data I v }
  return $v
}
proc hexio_render_int16 {v} { binary scan [binary format S $v] H* h; string toupper $h }
proc hexio_render_int32 {v} { binary scan [binary format I $v] H* h; string toupper $h }

# The test file itself.
source $::H(testfile)
