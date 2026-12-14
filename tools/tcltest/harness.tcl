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
# The test files are UTF-8 (as for a testfixture in a UTF-8 locale).
encoding system utf-8
set argv {}
set ::H(dir) [file dirname [file normalize [info script]]]

# ---------------------------------------------------------------------------
# The connection to the server
# ---------------------------------------------------------------------------

namespace eval ::srv {
  if {[info exists ::H(child)]} {
    # A child "testfixture" (see ::harness_child_open) shares the pipe.
    variable chan $::H(srvchan)
  } else {
    variable chan [open [list | $::H(server) $::H(log)] r+]
    fconfigure $chan -translation binary -buffering full
  }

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
  # (The requests of a child testfixture whose crash VFS crashed get the
  # reply "dead": its process is gone, so its script stops; see
  # ::harness_crash_exec.  Within a callback, it stops at the next request
  # made at the top level.)
  variable depth 0
  proc dead {} {
    variable depth
    set ::H(dead) 1
    if {$depth == 0} {
      interp cancel -unwind -- {} "child process exited abnormally"
    }
    error "child process exited abnormally"
  }
  proc call {args} {
    variable depth
    if {[info exists ::H(dead)]} { dead }
    send $args
    incr depth
    while 1 {
      set r [recv]
      switch -- [lindex $r 0] {
        call    { callback_func $r }
        cmp     { callback_cmp $r }
        auth    { callback_auth $r }
        vfs     { callback_vfs $r }
        vt      { callback_vt $r }
        tcl     { callback_tcl $r }
        hook    { callback_hook $r }
        f5tcall { callback_f5tcall $r }
        f5tcb   { callback_f5tcb $r }
        f5tqp   { callback_f5tqp $r }
        f5ttok  { callback_f5ttok $r }
        dead    { incr depth -1; dead }
        default {
          incr depth -1
          # (A child's statements: finalized when it is reaped.)
          if {[info exists ::H(child)] && [lindex $args 0] in {prepare prepare16}
           && [lindex $r 0] eq "ok" && [lindex $r 1] != 0} {
            lappend ::H(cstmts) [lindex $r 1]
          }
          return $r
        }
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
    if {$t eq "null"} {
      set v [expr {[info exists ::db::DB($name,null)] ? $::db::DB($name,null) : ""}]
    }
    lappend cmd $v
  }
  if {[catch {uplevel #0 $cmd} res]} {
    # (A function of test1.c ignores the error: its result is the message.)
    if {![info exists ::db::FNC($id)]} {
      send [list reterr [u8 $res]]
      return
    }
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
  array unset ::db::HOOK $name,*
  set ::db::DB($name,null) {}
  set ::db::DB($name,uri) [expr {$flags & 0x40}]
  proc ::$name {args} "::db::cmd [list $name] {*}\$args"
  return {}
}

# The handle of database command $name.
proc ::db::h {name} {
  # (A handle from sqlite3_connection_pointer names the connection too.)
  if {![info exists ::db::DB($name,h)] && [string is integer -strict $name]} {
    return $name
  }
  return $::db::DB($name,h)
}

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
      if {[lindex $s 0] eq "done"} break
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
      # ([return] in the script returns from the procedure that called
      # [db eval], past db, ::db::cmd and this.)
      if {$code == 2} { return -code return -level 3 $res }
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
# An incrblob channel is a reflected channel, which TCL names itself; the
# channel commands take (and their errors give) tclsqlite's name for it,
# "incrblob_N".
set ::db::INCRCOUNT 0
array set ::db::INCRREAL {}
array set ::db::INCRNAME {}
foreach cmd {puts gets read seek tell eof flush close fconfigure chan fcopy fblocked} {
  rename ::$cmd ::db::orig_$cmd
  proc ::$cmd {args} [string map [list CMD $cmd] {
    if {![array size ::db::INCRREAL]} { tailcall ::db::orig_CMD {*}$args }
    set a {}
    foreach x $args {
      if {[info exists ::db::INCRREAL($x)]} { lappend a $::db::INCRREAL($x) } else { lappend a $x }
    }
    set m {}
    foreach {k v} [array get ::db::INCRNAME] { lappend m "\"$k\"" "\"$v\"" }
    set code [catch {uplevel 1 [list ::db::orig_CMD {*}$a]} res opts]
    if {$code == 1} {
      set res [string map $m $res]
      return -code error -errorcode [dict get $opts -errorcode] $res
    }
    return -code $code $res
  }]
}
# The driver of an incrblob channel (tclsqlite's IncrblobChannelType), as
# a reflected channel: the blob is read, written and sized by the server.
proc ::db::incrblob_chan {b op c args} {
  switch -- $op {
    initialize { return {initialize finalize watch read write seek} }
    watch { return {} }
    finalize {
      set name [lindex $::db::INCR($c) 0]
      unset ::db::INCRREAL($::db::INCRNAME($c))
      unset ::db::INCR($c) ::db::ISEEK($c) ::db::INCRNAME($c)
      set rc [lindex [::srv::call blob_close $b] 1]
      if {$rc != 0} { error [errmsg $name] }
      return {}
    }
    read {
      set n [lindex $args 0]
      set nb [lindex [::srv::call blob_bytes $b] 1]
      if {$::db::ISEEK($c) + $n > $nb} { set n [expr {$nb - $::db::ISEEK($c)}] }
      if {$n <= 0} { return {} }
      set r [::srv::call blob_read $b $::db::ISEEK($c) $n]
      if {[lindex $r 1] != 0} { error [::harness_errname [lindex $r 1]] }
      incr ::db::ISEEK($c) $n
      return [lindex $r 2]
    }
    write {
      set data [lindex $args 0]
      set n [string length $data]
      set nb [lindex [::srv::call blob_bytes $b] 1]
      if {$::db::ISEEK($c) + $n > $nb} { error EINVAL }
      if {$n <= 0} { return 0 }
      set r [::srv::call blob_write $b $::db::ISEEK($c) $data $n]
      if {[lindex $r 1] != 0} { error EIO }
      incr ::db::ISEEK($c) $n
      return $n
    }
    seek {
      lassign $args off base
      switch -- $base {
        start { set ::db::ISEEK($c) $off }
        current { incr ::db::ISEEK($c) $off }
        end { set ::db::ISEEK($c) [expr {[lindex [::srv::call blob_bytes $b] 1] + $off}] }
      }
      return $::db::ISEEK($c)
    }
  }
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
      if {[lindex $s 0] eq "done"} { return {} }
      return [lindex $s 1 0]
    }
    exists {
      set sql [lindex $args 0]
      set p [prepare $name sql $level]
      if {$p eq ""} { return 0 }
      lassign $p st
      set s [step $name $st]
      finalize $name $st
      return [expr {[lindex $s 0] ne "done"}]
    }
    close {
      # closeIncrblobChannels
      foreach c [array names ::db::INCR] {
        if {[lindex $::db::INCR($c) 0] eq $name} { catch {close $c} }
      }
      ::srv::call close $h
      unset ::db::DB($name,h)
      array unset ::db::HOOK $name,*
      rename ::$name {}
      return {}
    }
    incrblob {
      set ro 0
      if {[llength $args] > 3 && [lindex $args 0] eq "-readonly"} {
        set ro 1
        set args [lrange $args 1 end]
      }
      if {[llength $args] != 3 && [llength $args] != 4} {
        error "wrong # args: should be \"$name incrblob ?-readonly? ?DB? TABLE COLUMN ROWID\""
      }
      set zdb main
      if {[llength $args] == 4} { set zdb [lindex $args 0] }
      lassign [lrange $args end-2 end] tab col row
      set r [::srv::call blob_open $h [::srv::u8 $zdb] [::srv::u8 $tab] \
          [::srv::u8 $col] $row [expr {!$ro}]]
      if {[lindex $r 1] != 0} { error [errmsg $name] }
      set c [::db::orig_chan create [expr {$ro ? {read} : {read write}}] \
          [list ::db::incrblob_chan [lindex $r 2]]]
      set ::db::INCR($c) [list $name [lindex $r 2]]
      set ::db::ISEEK($c) 0
      set z incrblob_[incr ::db::INCRCOUNT]
      set ::db::INCRNAME($c) $z
      set ::db::INCRREAL($z) $c
      return $z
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
      set code [catch {uplevel #$level $script} res]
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
    busy - commit_hook - trace {
      # (tclsqlite keeps a string: an empty one clears the callback.)
      if {[llength $args] > 1} {
        error "wrong # args: should be \"$name $sub [expr {$sub eq "busy" ? "CALLBACK" : "?CALLBACK?"}]\""
      }
      set old [expr {[info exists ::db::HOOK($name,$sub)] ? $::db::HOOK($name,$sub) : ""}]
      if {[llength $args] == 0} { return $old }
      set ::db::HOOK($name,$sub) [lindex $args 0]
      ::srv::call hook $h $sub [expr {[lindex $args 0] ne ""}]
      return {}
    }
    progress {
      set old [expr {[info exists ::db::HOOK($name,progress)] ? $::db::HOOK($name,progress) : ""}]
      if {[llength $args] == 0} {
        ::srv::call hook $h progress 0 0
        return $old
      }
      if {[llength $args] != 2} { error "wrong # args: should be \"$name progress N CALLBACK\"" }
      lassign $args n script
      if {![string is integer -strict $n]} { error "expected integer but got \"$n\"" }
      set ::db::HOOK($name,progress) $script
      ::srv::call hook $h progress [expr {$script ne ""}] $n
      return {}
    }
    update_hook - rollback_hook - wal_hook {
      # DbHookCmd: the old script is the result; an empty one clears it.
      if {[llength $args] > 1} { error "wrong # args: should be \"$name $sub ?SCRIPT?\"" }
      set old [expr {[info exists ::db::HOOK($name,$sub)] ? $::db::HOOK($name,$sub) : ""}]
      if {[llength $args] == 1} { set ::db::HOOK($name,$sub) [lindex $args 0] }
      # (DbHookCmd sets all three, so any of them drops the automatic
      # checkpoint, which is a WAL hook.)
      set on {}
      foreach k {update_hook rollback_hook wal_hook} {
        lappend on [expr {[info exists ::db::HOOK($name,$k)] && $::db::HOOK($name,$k) ne ""}]
      }
      ::srv::call hook $h dbhook {*}$on
      return $old
    }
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
between_opt 1 bloblit 1 builtin_test 1 carray 1 casesensitivelike 0 cast 1
check 1 columnmetadata 0 compileoption_diags 1 complete 1 compound 1
configslower 1.0 conflict 1 crashtest 1 cte 1 curdir 1 cursorhints 0
datetime 1 debug 0 decltype 1 default_autovacuum 0 default_ckptfullfsync 0
deprecated 1 deserialize 1 direct_read 1 dirsync 1 diskio 1 explain 1
fast_secure_delete 0 floatingpoint 1 foreignkey 1 fts3 1 fts3_unicode 1
fts4_deferred 1 fts5 1 geopoly 1 gettable 1 has_codec 0 hiddencolumns 0
icu 0 icu_collations 0 incrblob 1 integrityck 1 json1 1 legacyformat 0
lfs 1 like_match_blobs 1 like_opt 1 load_ext 0 localtime 1
lock_proxy_pragmas 0 lookaside 1 malloc_usable_size 0 mathlib 1 mem3 0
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
  sqlite3_test_control_pending_byte install_malloc_faultsim
  sqlite3_soft_heap_limit64
  sqlite3_hard_heap_limit64 sqlite3_config_memstatus database_never_corrupt
  extra_schema_checks sqlite3_memdebug_settitle vfs_unlink_test
  sqlite3_memdebug_backtrace
  sqlite3_memdebug_log show_memstats unregister_devsim unregister_jt_vfs
  unregister_demovfs sqlite3_soft_heap_limit sqlite3_db_release_memory
  database_may_be_corrupt sqlite3_db_config_lookaside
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
# fpnum_compare A B (test1.c): A and B as whitespace-separated tokens,
# numbers matching to 15 significant digits (allowing for rounding).
proc ::fp_c {s i} { return [string index $s $i] }
proc ::fp_d {c} { return [expr {$c ne "" && [string first $c 0123456789] >= 0}] }
proc ::fp_s {c} { return [expr {$c ne "" && [string first $c " \t\n\v\f\r"] >= 0}] }
proc fpnum_compare {zA zB} {
  set i 0; set j 0
  while 1 {
    while {[fp_s [fp_c $zA $i]]} { incr i }
    while {[fp_s [fp_c $zB $j]]} { incr j }
    if {[fp_c $zA $i] ne [fp_c $zB $j]} break
    if {[fp_c $zA $i] eq "-" && [fp_d [fp_c $zA [expr {$i+1}]]]} { incr i; incr j }
    if {![fp_d [fp_c $zA $i]]} {
      while {![fp_s [fp_c $zA $i]] && [fp_c $zA $i] ne "" && [fp_c $zA $i] eq [fp_c $zB $j]} { incr i; incr j }
      if {[fp_c $zA $i] ne [fp_c $zB $j]} break
      if {[fp_s [fp_c $zA $i]]} continue
      break
    }
    set nDigit 0
    while {[fp_c $zA $i] eq [fp_c $zB $j] && [fp_d [fp_c $zA $i]]} { incr i; incr j; incr nDigit }
    if {[fp_c $zA $i] ne [fp_c $zB $j]} break
    if {[fp_c $zA $i] eq ""} break
    if {[fp_c $zA $i] eq "." && [fp_c $zB $j] eq "."} {
      incr i; incr j
      while {[fp_c $zA $i] eq [fp_c $zB $j] && [fp_d [fp_c $zA $i]]} { incr i; incr j; incr nDigit }
      if {[fp_c $zA $i] eq ""} {
        while {[fp_c $zB $j] eq "0" || ([fp_d [fp_c $zB $j]] && $nDigit>=15)} { incr j; incr nDigit }
        break
      }
      if {[fp_c $zB $j] eq ""} {
        while {[fp_c $zA $i] eq "0" || ([fp_d [fp_c $zA $i]] && $nDigit>=15)} { incr i; incr nDigit }
        break
      }
      if {[fp_s [fp_c $zA $i]] && [fp_s [fp_c $zB $j]]} continue
      set a [fp_c $zA $i]; set b [fp_c $zB $j]
      if {[fp_d $a] && [fp_d $b]} {
        if {$a == $b+1 && ![fp_d [fp_c $zA [expr {$i+1}]]] && [fp_d [fp_c $zB [expr {$j+1}]]]} {
          incr j
          while {[fp_c $zB $j] eq "9"} { incr j; incr nDigit }
          if {$nDigit<14 && ![fp_d [fp_c $zB $j]]} break
          while {[fp_d [fp_c $zB $j]]} { incr j }
          incr i
        } elseif {$b == $a+1 && ![fp_d [fp_c $zB [expr {$j+1}]]] && [fp_d [fp_c $zA [expr {$i+1}]]]} {
          incr i
          while {[fp_c $zA $i] eq "9"} { incr i; incr nDigit }
          if {$nDigit<14 && ![fp_d [fp_c $zA $i]]} break
          while {[fp_d [fp_c $zA $i]]} { incr i }
          incr j
        } else {
          break
        }
      } elseif {![fp_d $a] && [fp_d $b]} {
        while {[fp_c $zB $j] eq "0"} { incr j; incr nDigit }
        if {$nDigit<15} break
        while {[fp_d [fp_c $zB $j]]} { incr j }
      } elseif {![fp_d $b] && [fp_d $a]} {
        while {[fp_c $zA $i] eq "0"} { incr i; incr nDigit }
        if {$nDigit<15} break
        while {[fp_d [fp_c $zA $i]]} { incr i }
      } else {
        break
      }
    }
    if {[fp_c $zA $i] eq "e" && [fp_c $zB $j] eq "e"} {
      incr i; incr j
      if {([fp_c $zA $i] eq "+" || [fp_c $zA $i] eq "-") && [fp_c $zB $j] eq [fp_c $zA $i]} { incr i; incr j }
      if {[fp_c $zA $i] ne [fp_c $zB $j]} {
        if {[fp_c $zA $i] eq "0" && [fp_c $zA [expr {$i+1}]] eq [fp_c $zB $j]} { incr i }
        if {[fp_c $zB $j] eq "0" && [fp_c $zB [expr {$j+1}]] eq [fp_c $zA $i]} { incr j }
      }
      while {[fp_c $zA $i] eq [fp_c $zB $j] && [fp_d [fp_c $zA $i]]} { incr i; incr j }
      if {[fp_c $zA $i] ne [fp_c $zB $j]} break
      if {[fp_c $zA $i] eq ""} break
      continue
    }
  }
  while {[fp_s [fp_c $zA $i]]} { incr i }
  while {[fp_s [fp_c $zB $j]]} { incr j }
  return [expr {[fp_c $zA $i] eq "" && [fp_c $zB $j] eq ""}]
}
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
source [file join [file dirname [info script]] fts5.tcl]
source [file join [file dirname [info script]] fts3.tcl]
# The simulated I/O errors (test2.c links these variables to the library's
# sqlite3_io_error_* globals): each read and write goes to the server.
# btree_from_db and btree_pager_stats (test3.c): a b-tree is named by its
# connection and database index.
proc btree_from_db {db {i 0}} { return [list bt [::db::h $db] $i] }
# btree_ismemdb BT (test3.c): is the b-tree's pager in memory?  (Over the
# public API: a pager in memory has no file open, but neither has a
# temporary one that has not spilled yet.)
proc btree_ismemdb {bt} {
  lassign $bt - h i
  set name [expr {$i == 0 ? "main" : $i == 1 ? "temp" : ""}]
  expr {![lindex [::srv::call hasfile $h $name] 1]}
}
proc btree_pager_stats {bt} {
  lassign $bt - h i
  set r [::srv::call pagerstats $h $i]
  if {[lindex $r 0] ne "ok"} { error [lindex $r 2] }
  set res {}
  foreach n {ref page max size state err hit miss ovfl read write} v [lrange $r 1 end] {
    lappend res $n $v
  }
  return $res
}
proc db_enter {db} {}
proc db_leave {db} {}

proc ::harness_ioerr_read {n name1 name2 op} {
  upvar 1 $name1 v
  set v [lindex [::srv::call ioerr get $n] 1]
}
proc ::harness_ioerr_write {n name1 name2 op} {
  upvar 1 $name1 v
  ::srv::call ioerr set $n $v
}
foreach {v n} {
  ::sqlite_io_error_pending pending  ::sqlite_io_error_hit hit
  ::sqlite_io_error_hardhit hardhit  ::sqlite_io_error_persist persist
  ::sqlite_io_error_benign benign    ::sqlite_diskfull_pending diskfull_pending
  ::sqlite_diskfull diskfull
} {
  set $v 0
  trace add variable $v read [list ::harness_ioerr_read $n]
  trace add variable $v write [list ::harness_ioerr_write $n]
}

# tester.tcl's start-up (skipped, as ::cmdlinearg is set): the test
# functions go in every connection.  (A child testfixture, see
# ::harness_child_open, has the commands only.)
if {![info exists ::H(child)]} {
  autoinstall_test_functions
  source $::testdir/tester.tcl
}

# Out-of-memory injection is not compared (the port does not allocate as
# C does); do_ioerr_test, with simulated I/O errors, is.  (malloc_common.tcl
# defines the real do_faultsim_test where a test sources it.)
proc do_faultsim_test {args} {}
proc do_malloc_test {args} {}

proc save_prng_state {} { ::srv::call prng save; return {} }
proc restore_prng_state {} { ::srv::call prng restore; return {} }
proc reset_prng_state {} { ::srv::call prng reset; return {} }
proc sqlite3_extended_result_codes {db onoff} {
  ::srv::call xcodes [::db::h $db] [expr {$onoff ? 1 : 0}]
  return 0
}

# The name of each test goes to the server, so a difference found by the
# replay can be placed.
if {![info exists ::H(child)]} {
  rename do_test ::harness_do_test
  proc do_test {name args} {
    fix_testname name
    ::srv::call note [::srv::u8 $name]
    uplevel 1 [list ::harness_do_test $name {*}$args]
  }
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
  if {[llength $args] >= 2 && [lindex $args 0] eq [info nameofexecutable]
   && [file isfile [lindex $args 1]] && [lindex $args end] ne "&"} {
    return [::harness_crash_exec [lindex $args 1]]
  }
  return [uplevel 1 [list ::harness_exec {*}$args]]
}
# A child testfixture running a script (crashsql's [exec testfixture
# crash.tcl]): an interpreter with this harness and the same server, as for
# ::harness_child_open.  Its exit, normal or by the crash VFS (crash.c),
# loses what the crash VFS had not yet written, and leaves the disk as it
# is while its connections are closed.  A crash, or a script error, is a
# child that "exited abnormally"; the writecrash VFS's abort, a child killed
# by SIGABRT.
proc ::harness_crash_exec {script} {
  ::srv::call crashchild 1
  set i [interp create]
  interp share {} $::srv::chan $i
  $i eval [list set ::argv [list $::H(server) $::H(log) $::H(testfile)]]
  $i eval [list set ::H(child) 1]
  $i eval [list set ::H(crashchild) 1]
  $i eval [list set ::H(srvchan) $::srv::chan]
  $i eval [list source [file join $::H(dir) harness.tcl]]
  # (Its [exit] ends the script.)
  $i eval {
    proc exit {{code 0}} {
      set ::H(exited) $code
      interp cancel -unwind -- {} "exit"
    }
  }
  set rc [catch {$i eval [list source $script]} msg]
  if {[$i eval {info exists ::H(exited)}]} {
    set rc [expr {[$i eval {set ::H(exited)}] != 0}]
  }
  set crashed [lindex [::srv::call crashchild 0] 1]
  ::harness_child_reap $i
  interp delete $i
  ::srv::call crashchild 2
  if {$crashed == 2} { error "child killed: SIGABRT" }
  if {$rc || $crashed} { error "child process exited abnormally" }
  return {}
}
# [cd]: the server follows, so relative paths stay the same for it.
rename ::cd ::harness_cd
proc ::cd {args} {
  uplevel 1 [list ::harness_cd {*}$args]
  ::srv::call fchdir [::srv::u8 [pwd]]
  return {}
}
rename ::open ::harness_open
rename ::close ::harness_close
proc ::open {name {access r} args} {
  if {[string index $name 0] eq "|" && [string match "*tf_main.tcl*" $name]} {
    return [::harness_child_open]
  }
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

# ---------------------------------------------------------------------------
# Child testfixture processes (lock_common.tcl's launch_testfixture: a pipe
# to "testfixture tf_main.tcl", which runs each script sent to it and
# answers "[list RC RESULT]" and "OVER").  A child is an interpreter here,
# with this harness and the same server, behind a reflected channel; its
# connections are the server's like the parent's, and a script runs as soon
# as its "OVER" is written.  Closing the channel closes its connections, as
# the child's exit would release their locks.
# ---------------------------------------------------------------------------
proc ::harness_child_open {} {
  set i [interp create]
  interp share {} $::srv::chan $i
  $i eval [list set ::argv [list $::H(server) $::H(log) $::H(testfile)]]
  $i eval [list set ::H(child) 1]
  $i eval [list set ::H(srvchan) $::srv::chan]
  $i eval [list source [file join $::H(dir) harness.tcl]]
  set c [chan create {read write} [list ::harness_child_chan $i]]
  set ::H(childin,$c) ""
  set ::H(childscript,$c) ""
  set ::H(childout,$c) ""
  set ::H(childwatch,$c) {}
  return $c
}
# The end of a child: its statements finalized, its connections closed.
proc ::harness_child_reap {i} {
  $i eval {
    unset -nocomplain ::H(dead)
    set ::srv::depth 0
    if {[info exists ::H(cstmts)]} {
      foreach h $::H(cstmts) { ::srv::call finalize $h }
      unset ::H(cstmts)
    }
    foreach k [array names ::db::DB *,h] {
      catch {[lindex [split $k ,] 0] close}
    }
  }
}
proc ::harness_child_post {c} {
  if {"read" in $::H(childwatch,$c) && $::H(childout,$c) ne ""} {
    after 0 [list catch [list chan postevent $c read]]
  }
}
proc ::harness_child_chan {i op c args} {
  switch -- $op {
    initialize { return {initialize finalize watch read write} }
    finalize {
      if {![info exists ::H(childdead,$c)]} {
        ::harness_child_reap $i
      }
      interp delete $i
      foreach k {childin childscript childout childwatch childdead} {
        unset -nocomplain ::H($k,$c)
      }
      return {}
    }
    watch {
      set ::H(childwatch,$c) [lindex $args 0]
      ::harness_child_post $c
      return {}
    }
    write {
      set data [lindex $args 0]
      append ::H(childin,$c) [encoding convertfrom utf-8 $data]
      while {[set n [string first "\n" $::H(childin,$c)]] >= 0} {
        set line [string range $::H(childin,$c) 0 [expr {$n-1}]]
        set ::H(childin,$c) [string range $::H(childin,$c) [expr {$n+1}] end]
        if {[info exists ::H(childdead,$c)]} {
          # (Written to a child that is gone.)
        } elseif {$line eq "OVER"} {
          set rc [catch {$i eval $::H(childscript,$c)} res]
          set ::H(childscript,$c) ""
          if {[$i eval {info exists ::H(aborted)}]} {
            # sqlite_abort: the child is gone, its connections with it.
            ::harness_child_reap $i
            set ::H(childdead,$c) 1
          } else {
            append ::H(childout,$c) [encoding convertto utf-8 "[list $rc $res]\nOVER\n"]
          }
        } else {
          append ::H(childscript,$c) "$line\n"
        }
      }
      ::harness_child_post $c
      return [string length $data]
    }
    read {
      set n [lindex $args 0]
      if {$::H(childout,$c) eq "" && [info exists ::H(childdead,$c)]} { return "" }
      if {$::H(childout,$c) eq ""} { error EAGAIN }
      set r [string range $::H(childout,$c) 0 [expr {$n-1}]]
      set ::H(childout,$c) [string range $::H(childout,$c) $n end]
      return $r
    }
  }
}

# The test file itself.
if {![info exists ::H(child)]} { source $::H(testfile) }
