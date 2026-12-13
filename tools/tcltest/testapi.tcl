# Testfixture's C API commands (src/test1.c and friends), for harness.tcl.
# Each one is a request to the server, so the replay checks the port's API
# the same way.

# sqlite3ErrName
array set ::harness_errname {
  0 SQLITE_OK
  1 SQLITE_ERROR
  2 SQLITE_INTERNAL
  3 SQLITE_PERM
  4 SQLITE_ABORT
  5 SQLITE_BUSY
  6 SQLITE_LOCKED
  7 SQLITE_NOMEM
  8 SQLITE_READONLY
  9 SQLITE_INTERRUPT
  10 SQLITE_IOERR
  11 SQLITE_CORRUPT
  12 SQLITE_NOTFOUND
  13 SQLITE_FULL
  14 SQLITE_CANTOPEN
  15 SQLITE_PROTOCOL
  16 SQLITE_EMPTY
  17 SQLITE_SCHEMA
  18 SQLITE_TOOBIG
  19 SQLITE_CONSTRAINT
  20 SQLITE_MISMATCH
  21 SQLITE_MISUSE
  22 SQLITE_NOLFS
  23 SQLITE_AUTH
  24 SQLITE_FORMAT
  25 SQLITE_RANGE
  26 SQLITE_NOTADB
  27 SQLITE_NOTICE
  28 SQLITE_WARNING
  100 SQLITE_ROW
  101 SQLITE_DONE
  257 SQLITE_ERROR_MISSING_COLLSEQ
  261 SQLITE_BUSY_RECOVERY
  262 SQLITE_LOCKED_SHAREDCACHE
  264 SQLITE_READONLY_RECOVERY
  266 SQLITE_IOERR_READ
  267 SQLITE_CORRUPT_VTAB
  270 SQLITE_CANTOPEN_NOTEMPDIR
  275 SQLITE_CONSTRAINT_CHECK
  283 SQLITE_NOTICE_RECOVER_WAL
  284 SQLITE_WARNING_AUTOINDEX
  513 SQLITE_ERROR_RETRY
  516 SQLITE_ABORT_ROLLBACK
  517 SQLITE_BUSY_SNAPSHOT
  522 SQLITE_IOERR_SHORT_READ
  526 SQLITE_CANTOPEN_ISDIR
  531 SQLITE_CONSTRAINT_COMMITHOOK
  539 SQLITE_NOTICE_RECOVER_ROLLBACK
  769 SQLITE_ERROR_SNAPSHOT
  776 SQLITE_READONLY_ROLLBACK
  778 SQLITE_IOERR_WRITE
  782 SQLITE_CANTOPEN_FULLPATH
  787 SQLITE_CONSTRAINT_FOREIGNKEY
  795 SQLITE_NOTICE_RBU
  1032 SQLITE_READONLY_DBMOVED
  1034 SQLITE_IOERR_FSYNC
  1038 SQLITE_CANTOPEN_CONVPATH
  1043 SQLITE_CONSTRAINT_FUNCTION
  1288 SQLITE_READONLY_CANTINIT
  1290 SQLITE_IOERR_DIR_FSYNC
  1299 SQLITE_CONSTRAINT_NOTNULL
  1544 SQLITE_READONLY_DIRECTORY
  1546 SQLITE_IOERR_TRUNCATE
  1550 SQLITE_CANTOPEN_SYMLINK
  1555 SQLITE_CONSTRAINT_PRIMARYKEY
  1802 SQLITE_IOERR_FSTAT
  1811 SQLITE_CONSTRAINT_TRIGGER
  2058 SQLITE_IOERR_UNLOCK
  2067 SQLITE_CONSTRAINT_UNIQUE
  2314 SQLITE_IOERR_RDLOCK
  2323 SQLITE_CONSTRAINT_VTAB
  2570 SQLITE_IOERR_DELETE
  2579 SQLITE_CONSTRAINT_ROWID
  3082 SQLITE_IOERR_NOMEM
  3338 SQLITE_IOERR_ACCESS
  3594 SQLITE_IOERR_CHECKRESERVEDLOCK
  3850 SQLITE_IOERR_LOCK
  4106 SQLITE_IOERR_CLOSE
  4362 SQLITE_IOERR_DIR_CLOSE
  4618 SQLITE_IOERR_SHMOPEN
  4874 SQLITE_IOERR_SHMSIZE
  5130 SQLITE_IOERR_SHMLOCK
  5386 SQLITE_IOERR_SHMMAP
  5642 SQLITE_IOERR_SEEK
  5898 SQLITE_IOERR_DELETE_NOENT
  6154 SQLITE_IOERR_MMAP
  6410 SQLITE_IOERR_GETTEMPPATH
  6666 SQLITE_IOERR_CONVPATH
}
proc ::harness_errname {rc} {
  if {[info exists ::harness_errname($rc)]} { return $::harness_errname($rc) }
  set p [expr {$rc & 0xff}]
  if {[info exists ::harness_errname($p)]} { return $::harness_errname($p) }
  return "SQLITE_UNKNOWN($rc)"
}

# getDbPointer: a database command, or the handle sqlite3_connection_pointer
# gave.
proc ::harness_db {x} {
  if {[info exists ::db::DB($x,h)]} { return $::db::DB($x,h) }
  if {[string is integer -strict $x]} { return $x }
  return 0
}
# getStmtPointer: "stmtN" is statement N of the server.
proc ::harness_stmt {x} {
  if {[regexp {^stmt([0-9]+)$} $x -> n]} { return $n }
  return 0
}

# The compile-time limits and settings testfixture links to variables
# (test_config.c, test2.c).
foreach {k v} {
  SQLITE_MAX_LENGTH 1000000000 SQLITE_MAX_COLUMN 2000
  SQLITE_MAX_SQL_LENGTH 1000000000 SQLITE_MAX_EXPR_DEPTH 1000
  SQLITE_MAX_COMPOUND_SELECT 500 SQLITE_MAX_VDBE_OP 250000000
  SQLITE_MAX_FUNCTION_ARG 1000 SQLITE_MAX_VARIABLE_NUMBER 32766
  SQLITE_MAX_PAGE_SIZE 65536 SQLITE_MAX_PAGE_COUNT 4294967294
  SQLITE_MAX_LIKE_PATTERN_LENGTH 50000 SQLITE_MAX_TRIGGER_DEPTH 1000
  SQLITE_DEFAULT_CACHE_SIZE -2000 SQLITE_DEFAULT_PAGE_SIZE 4096
  SQLITE_DEFAULT_FILE_FORMAT 4 SQLITE_DEFAULT_SYNCHRONOUS 2
  SQLITE_DEFAULT_WAL_SYNCHRONOUS 2 SQLITE_MAX_ATTACHED 10
  SQLITE_MAX_DEFAULT_PAGE_SIZE 8192 SQLITE_MAX_WORKER_THREADS 8
  SQLITE_MAX_SCHEMA 10000000 SQLITE_MAX_TRIGGER_STEPS 65000
  TEMP_STORE 1 sqlite_pending_byte 1073741824
} { set ::$k $v }

proc ::harness_prepare {ver db sql bytes tailvar {flags 0}} {
  set b [::srv::u8 $sql]
  if {$bytes >= 0} { set b [string range $b 0 [expr {$bytes - 1}]] }
  set r [::srv::call prepare [::harness_db $db] $b $ver $flags]
  if {[lindex $r 0] ne "ok"} {
    return -code error "([lindex $r 1]) [::srv::fromu8 [lindex $r 2]]"
  }
  if {$tailvar ne ""} {
    upvar 2 $tailvar tail
    set tail [::srv::fromu8 [lindex $r 2]]
  }
  set st [lindex $r 1]
  if {$st == 0} { return {} }
  return stmt$st
}
proc sqlite3_prepare {db sql bytes {tailvar ""}} {
  ::harness_prepare 1 $db $sql $bytes $tailvar
}
proc sqlite3_prepare_v2 {db sql bytes {tailvar ""}} {
  ::harness_prepare 2 $db $sql $bytes $tailvar
}
proc sqlite3_prepare_v3 {db sql bytes flags {tailvar ""}} {
  ::harness_prepare 3 $db $sql $bytes $tailvar $flags
}
proc sqlite3_step {st} {
  set r [::srv::call step [::harness_stmt $st]]
  if {[lindex $r 0] eq "row"} { return SQLITE_ROW }
  return [::harness_errname [lindex $r 1]]
}
proc sqlite3_finalize {st} {
  ::harness_errname [lindex [::srv::call finalize [::harness_stmt $st]] 1]
}
proc sqlite3_reset {st} {
  ::harness_errname [lindex [::srv::call reset [::harness_stmt $st]] 1]
}
proc sqlite3_clear_bindings {st} {
  ::harness_errname [lindex [::srv::call clear_bindings [::harness_stmt $st]] 1]
}
proc ::harness_col {st i kind} {
  lindex [::srv::call col [::harness_stmt $st] $i $kind] 1
}
proc ::harness_coltext {st i kind} {
  lassign [::srv::value [::harness_col $st $i $kind]] t v
  return $v
}
proc sqlite3_column_count {st} { ::harness_col $st 0 count }
proc sqlite3_data_count {st} { ::harness_col $st 0 data_count }
proc sqlite3_column_type {st i} {
  lindex {- INTEGER FLOAT TEXT BLOB NULL} [::harness_col $st $i type]
}
proc sqlite3_column_int {st i} { ::harness_col $st $i int }
proc sqlite3_column_int64 {st i} { ::harness_col $st $i int64 }
proc sqlite3_column_bytes {st i} { ::harness_col $st $i bytes }
proc sqlite3_column_bytes16 {st i} { ::harness_col $st $i bytes16 }
proc sqlite3_column_double {st i} {
  lindex [::srv::value [::harness_col $st $i double]] 1
}
proc sqlite3_column_text {st i} { ::harness_coltext $st $i text }
proc sqlite3_column_blob {st i} { ::harness_coltext $st $i blob }
proc sqlite3_column_name {st i} { ::harness_coltext $st $i name }
proc sqlite3_column_decltype {st i} { ::harness_coltext $st $i decltype }
proc sqlite3_bind_parameter_count {st} {
  lindex [::srv::call bparam [::harness_stmt $st] count] 1
}
proc sqlite3_bind_parameter_name {st i} {
  lindex [::srv::value [lindex [::srv::call bparam [::harness_stmt $st] name $i] 1]] 1
}
proc sqlite3_bind_parameter_index {st name} {
  lindex [::srv::call bparam [::harness_stmt $st] index [::srv::u8 $name]] 1
}
proc ::harness_bind {st i v} {
  set rc [lindex [::srv::call bind [::harness_stmt $st] $i $v] 1]
  if {$rc != 0} { return -code error [::harness_errname $rc] }
  return {}
}
proc sqlite3_bind_int {st i v} { ::harness_bind $st $i "i[expr {int($v)}]" }
proc sqlite3_bind_int64 {st i v} { ::harness_bind $st $i "i[expr {wide($v)}]" }
proc sqlite3_bind_double {st i v} {
  ::harness_bind $st $i "r[binary format q [expr {double($v)}]]"
}
proc sqlite3_bind_null {st i} { ::harness_bind $st $i n }
proc sqlite3_bind_zeroblob {st i n} { ::harness_bind $st $i "z$n" }
proc sqlite3_bind_text {st i v n} {
  set b [::srv::u8 $v]
  if {$n >= 0} { set b [string range $b 0 [expr {$n - 1}]] }
  ::harness_bind $st $i "t$b"
}
proc sqlite3_bind_blob {args} {
  if {[lindex $args 0] eq "-static"} { set args [lrange $args 1 end] }
  lassign $args st i v n
  if {$n ne "" && $n >= 0} { set v [string range $v 0 [expr {$n - 1}]] }
  ::harness_bind $st $i "b$v"
}
proc ::harness_dbinfo {db i} { lindex [::srv::call dbinfo [::harness_db $db]] $i }
proc sqlite3_errcode {db} { ::harness_errname [::harness_dbinfo $db 1] }
proc sqlite3_extended_errcode {db} { ::harness_errname [::harness_dbinfo $db 2] }
proc sqlite3_errmsg {db} { ::srv::fromu8 [::harness_dbinfo $db 3] }
proc sqlite3_changes {db} { ::harness_dbinfo $db 4 }
proc sqlite3_total_changes {db} { ::harness_dbinfo $db 5 }
proc sqlite3_last_insert_rowid {db} { ::harness_dbinfo $db 6 }
proc sqlite3_get_autocommit {db} { ::harness_dbinfo $db 7 }
proc ::harness_dbapi {db kind {arg ""}} {
  lindex [::srv::call dbapi [::harness_db $db] $kind [::srv::u8 $arg]] 1
}
proc sqlite3_txn_state {db {schema ""}} { ::harness_dbapi $db txn_state $schema }
proc sqlite3_db_filename {db name} {
  lindex [::srv::value [::harness_dbapi $db filename $name]] 1
}
proc sqlite3_db_readonly {db name} { ::harness_dbapi $db readonly $name }
proc sqlite3_db_cacheflush {db} {
  set rc [::harness_dbapi $db cacheflush]
  if {$rc != 0} { return -code error [::harness_errname $rc] }
  return {}
}
proc sqlite3_error_offset {db} { ::harness_dbapi $db error_offset }

proc sqlite3_exec {db sql} {
  # %XX in the SQL is the byte XX (test_exec).
  set b [::srv::u8 $sql]
  set out {}
  while {[regexp -indices {%([0-9a-fA-F]{2})} $b m g]} {
    append out [string range $b 0 [expr {[lindex $m 0] - 1}]]
    append out [binary format H2 [string range $b {*}$g]]
    set b [string range $b [expr {[lindex $m 1] + 1}] end]
  }
  set b $out$b
  set r [::srv::call exec [::harness_db $db] $b]
  set rc [lindex $r 1]
  if {$rc != 0} {
    return [list $rc [lindex [::srv::value [lindex $r 2]] 1]]
  }
  set out {}
  foreach v [lrange $r 4 end] {
    lassign [::srv::value $v] t x
    lappend out [expr {$t eq "null" ? "NULL" : $x}]
  }
  return [list $rc $out]
}

# test_limit
foreach {k v} {
  SQLITE_LIMIT_LENGTH 0 SQLITE_LIMIT_SQL_LENGTH 1 SQLITE_LIMIT_COLUMN 2
  SQLITE_LIMIT_EXPR_DEPTH 3 SQLITE_LIMIT_COMPOUND_SELECT 4
  SQLITE_LIMIT_VDBE_OP 5 SQLITE_LIMIT_FUNCTION_ARG 6 SQLITE_LIMIT_ATTACHED 7
  SQLITE_LIMIT_LIKE_PATTERN_LENGTH 8 SQLITE_LIMIT_VARIABLE_NUMBER 9
  SQLITE_LIMIT_TRIGGER_DEPTH 10 SQLITE_LIMIT_WORKER_THREADS 11
  SQLITE_LIMIT_PARSER_DEPTH 12 SQLITE_LIMIT_SCHEMA 13
  SQLITE_LIMIT_TRIGGER_STEPS 14
  SQLITE_LIMIT_TOOSMALL -1 SQLITE_LIMIT_TOOBIG 15
} { set ::harness_limit($k) $v }
proc sqlite3_limit {db id val} {
  if {![info exists ::harness_limit($id)]} { error "unknown limit type: $id" }
  lindex [::srv::call limit [::harness_db $db] $::harness_limit($id) $val] 1
}

# test_sqlite3_db_config
foreach {k v} {
  FKEY 1002 TRIGGER 1003 FTS3_TOKENIZER 1004 LOAD_EXTENSION 1005
  NO_CKPT_ON_CLOSE 1006 QPSG 1007 TRIGGER_EQP 1008 RESET_DB 1009
  DEFENSIVE 1010 WRITABLE_SCHEMA 1011 LEGACY_ALTER_TABLE 1012 DQS_DML 1013
  DQS_DDL 1014 LEGACY_FILE_FORMAT 1016 TRUSTED_SCHEMA 1017
  STMT_SCANSTATUS 1018 REVERSE_SCANORDER 1019 ATTACH_CREATE 1020
  ATTACH_WRITE 1021 COMMENTS 1022 FP_DIGITS 1023
} { set ::harness_dbconfig($k) $v }
proc sqlite3_db_config {db setting {val -1}} {
  foreach p {SQLITE_ DBCONFIG_ ENABLE_} {
    if {[string match $p* $setting]} { set setting [string range $setting [string length $p] end] }
  }
  if {![info exists ::harness_dbconfig($setting)]} {
    error "unknown sqlite3_db_config setting"
  }
  lindex [::srv::call db_config [::harness_db $db] $::harness_dbconfig($setting) $val] 2
}

# The port has no shared cache (PORTING.md), so neither server turns it on:
# shared_cache is off in sqlite_options, and this only keeps the setting.
proc sqlite3_enable_shared_cache {args} {
  set old [expr {[info exists ::harness_shared] ? $::harness_shared : 0}]
  if {[llength $args]} { set ::harness_shared [expr {[lindex $args end] ? 1 : 0}] }
  return $old
}

# test_open, sqlite_test_close, sqlite_test_close_v2: the "pointer" of a
# connection is its handle.
proc sqlite3_open {{file ""} {opts {}}} {
  set r [::srv::call open [::srv::u8 $file] 6 {} 1]
  if {[lindex $r 0] ne "ok"} { return [lindex $r 3] }
  return [lindex $r 1]
}
proc sqlite3_close {db} {
  ::harness_errname [lindex [::srv::call close [::harness_db $db]] 1]
}
proc sqlite3_close_v2 {db} {
  ::harness_errname [lindex [::srv::call close [::harness_db $db] 2] 1]
}

# test_test_control: the controls that a connection can show.
proc sqlite3_test_control {op args} {
  switch -- $op {
    SQLITE_TESTCTRL_INTERNAL_FUNCTIONS {
      ::srv::call testctrl 17 [::harness_db [lindex $args 0]]
    }
    SQLITE_TESTCTRL_SORTER_MMAP {
      ::srv::call testctrl 24 [::harness_db [lindex $args 0]] [lindex $args 1]
    }
    SQLITE_TESTCTRL_IMPOSTER {
      lassign $args db name onoff tnum
      ::srv::call testctrl 25 [::harness_db $db] [::srv::u8 $name] \
          [expr {$onoff ? 1 : 0}] $tnum
    }
    default { error "harness: unsupported test control $op" }
  }
  return {}
}

# test_atomic_batch_write: no file system here has batch-atomic writes;
# the database is opened and closed as the C command does.
proc atomic_batch_write {path} {
  set h [sqlite3_open $path]
  if {$h ne ""} { sqlite3_close $h }
  return 0
}

# testvfs (test_vfs.c): the VFS lives in the server (tvfs.c, and the
# port's in crates/tcltest); its script runs here when the server sends
# "vfs NAME METHOD ARG...".
namespace eval ::tvfs {}
proc ::harness_prefix {word list what} {
  if {[lsearch -exact $list $word] >= 0} { return $word }
  set m [lsearch -all -inline -glob $list [string map {* \\* ? \\? [ \\[} $word]*]
  if {[llength $m] == 1} { return [lindex $m 0] }
  error "bad $what \"$word\": must be [join [lrange $list 0 end-1] {, }], or [lindex $list end]"
}
proc testvfs {name args} {
  if {[llength $args] % 2} {
    error {wrong # args: should be "testvfs VFSNAME ?-noshm BOOL? ?-fullshm BOOL? ?-default BOOL? ?-mxpathname INT? ?-szosfile INT? ?-iversion INT?"}
  }
  set noshm 0; set fullshm 0; set default 0; set iversion 3; set mxpath -1; set szos 0
  foreach {k v} $args {
    set n [string length $k]
    if {$n > 2 && [string equal -length $n $k -noshm]} {
      set noshm [string is true -strict $v]; if {$noshm} { set fullshm 0 }
    } elseif {$n > 2 && [string equal -length $n $k -default]} {
      set default [string is true -strict $v]
    } elseif {$n > 2 && [string equal -length $n $k -szosfile]} {
      set szos $v
    } elseif {$n > 2 && [string equal -length $n $k -mxpathname]} {
      set mxpath $v
    } elseif {$n > 2 && [string equal -length $n $k -iversion]} {
      set iversion $v
    } elseif {$n > 2 && [string equal -length $n $k -fullshm]} {
      set fullshm [string is true -strict $v]; if {$fullshm} { set noshm 0 }
    } else {
      error {wrong # args: should be "testvfs VFSNAME ?-noshm BOOL? ?-fullshm BOOL? ?-default BOOL? ?-mxpathname INT? ?-szosfile INT? ?-iversion INT?"}
    }
  }
  ::srv::call tvfs_new $name $noshm $fullshm $default $iversion $mxpath $szos
  set ::tvfs::SCRIPT($name) {}
  set ::tvfs::DEVCHAR($name) -1
  uplevel #0 [list proc $name {sub args} "::tvfs::cmd [list $name] \$sub {*}\$args"]
  return {}
}
set ::tvfs::METHODS {
  xShmOpen 0x1 xShmLock 0x10 xShmBarrier 0x40 xShmUnmap 0x80 xShmMap 0x20
  xSync 0x200 xDelete 0x400 xWrite 0x1000 xRead 0x10000 xTruncate 0x2000
  xOpen 0x100 xClose 0x800 xAccess 0x4000 xFullPathname 0x8000
  xUnlock 0x20000 xLock 0x40000 xCheckReservedLock 0x80000
  xFileControl 0x100000 xSleep 0x200000
}
set ::tvfs::DEVFLAGS {
  default -1 atomic 0x1 atomic512 0x2 atomic1k 0x4 atomic2k 0x8 atomic4k 0x10
  atomic8k 0x20 atomic16k 0x40 atomic32k 0x80 atomic64k 0x100
  sequential 0x400 safe_append 0x200 undeletable_when_open 0x800
  powersafe_overwrite 0x1000 immutable 0x2000
}
proc ::tvfs::cmd {name sub args} {
  set sub [::harness_prefix $sub {shm delete filter ioerr fullerr cantopenerr script devchar sectorsize} subcommand]
  switch -- $sub {
    script {
      if {[llength $args] == 1} {
        set ::tvfs::SCRIPT($name) [lindex $args 0]
        ::srv::call tvfs $name script [expr {[string length [lindex $args 0]] > 0}]
      }
      return $::tvfs::SCRIPT($name)
    }
    filter {
      set mask 0
      foreach m [lindex $args 0] {
        set i [lsearch -exact $::tvfs::METHODS $m]
        if {$i < 0 || $i % 2} { error "unknown method: $m" }
        set mask [expr {$mask | [lindex $::tvfs::METHODS [expr {$i + 1}]]}]
      }
      ::srv::call tvfs $name filter $mask
      return {}
    }
    ioerr - fullerr - cantopenerr {
      if {[llength $args] == 2} {
        set r [::srv::call tvfs $name $sub [lindex $args 0] [string is true -strict [lindex $args 1]]]
      } else {
        set r [::srv::call tvfs $name $sub]
      }
      return [lindex $r 1]
    }
    delete {
      ::srv::call tvfs $name delete
      unset -nocomplain ::tvfs::SCRIPT($name)
      rename ::$name {}
      return {}
    }
    devchar {
      if {[llength $args] == 1} {
        set flags [lindex $args 0]
        set new 0
        set names {}
        foreach {k v} $::tvfs::DEVFLAGS { lappend names $k }
        foreach fl $flags {
          set fl [::harness_prefix $fl $names flag]
          set v [dict get $::tvfs::DEVFLAGS $fl]
          if {$v < 0 && [llength $flags] > 1} { error "bad flags: $flags" }
          set new [expr {$new | $v}]
        }
        set r [::srv::call tvfs $name devchar [expr {$new | 0x10000000}]]
      } else {
        set r [::srv::call tvfs $name devchar]
      }
      set cur [lindex $r 1]
      set out {}
      foreach {k v} $::tvfs::DEVFLAGS {
        if {$cur & $v} { lappend out $k }
      }
      return $out
    }
    sectorsize {
      if {[llength $args] == 1} {
        set r [::srv::call tvfs $name sectorsize [lindex $args 0]]
      } else {
        set r [::srv::call tvfs $name sectorsize]
      }
      return [lindex $r 1]
    }
    shm {
      set f [::srv::u8 [lindex $args 0]]
      if {[llength $args] == 2} {
        set r [::srv::call tvfs $name shm $f [lindex $args 1]]
      } else {
        set r [::srv::call tvfs $name shm $f]
      }
      if {[lindex $r 0] ne "ok"} { error [::srv::fromu8 [lindex $r 2]] }
      return [lindex $r 1]
    }
  }
}
proc ::srv::callback_vfs {r} {
  set name [lindex $r 1]
  set res {}
  if {[info exists ::tvfs::SCRIPT($name)] && $::tvfs::SCRIPT($name) ne ""} {
    set cmd $::tvfs::SCRIPT($name)
    foreach a [lrange $r 2 end] { lappend cmd [fromu8 $a] }
    if {[catch {uplevel #0 $cmd} res]} {
      catch { bgerror $res }
      set res {}
    }
  }
  send [list ret "t[u8 $res]"]
}

# register_tcl_module (test_bestindex.c): virtual tables whose methods are
# a TCL command.  The module lives in the server (tclvt.c, and the port's
# in crates/tcltest); it calls back with "vt MODE CMD METHOD WORD...",
# each WORD a text ("t...") or a list ("lN" and N words).  MODE says how
# the reply is shaped: s (the result, or its error), b (xBestIndex's
# key/value pairs), f (xFilter's), i (an integer), n (xFindFunction's
# integer, 0 on failure), r (the result, an error message included).
proc register_tcl_module {args} {
  if {[llength $args] != 1 && [llength $args] != 2} {
    error {wrong # args: should be "register_tcl_module DB ?DEFAULT-CMD?"}
  }
  set h [::harness_db [lindex $args 0]]
  if {[llength $args] == 2} {
    ::srv::call tclmod $h [::srv::u8 [lindex $args 1]]
  } else {
    ::srv::call tclmod $h
  }
  return
}
proc ::srv::vt_words {r ivar} {
  upvar $ivar i
  set w [lindex $r $i]
  incr i
  if {[string index $w 0] eq "l"} {
    set out {}
    set n [string range $w 1 end]
    for {set k 0} {$k < $n} {incr k} { lappend out [vt_words $r i] }
    return $out
  }
  return [fromu8 [string range $w 1 end]]
}
proc ::srv::vt_int {v what} {
  if {![string is $what -strict $v]} {
    error "expected [expr {$what eq "double" ? "floating-point number" : "integer"}] but got \"$v\""
  }
  if {$what eq "double"} { return [expr {double($v)}] }
  return [expr {wide($v)}]
}
proc ::srv::callback_vt {r} {
  set mode [lindex $r 1]
  set cmd [fromu8 [lindex $r 2]]
  lappend cmd [fromu8 [lindex $r 3]]
  set i 4
  while {$i < [llength $r]} { lappend cmd [vt_words $r i] }
  # Testfixture passes xFilter's idxNum and xFindFunction's nArg as
  # integers (which a script may bind to SQL).
  set m [lindex $r 3]
  if {$m in {xFilter xFindFunction}} {
    set k [expr {[llength $cmd] - ($m eq "xFilter" ? 3 : 2)}]
    lset cmd $k [expr {int([lindex $cmd $k])}]
  }
  set hdl ""
  if {[lindex $cmd end-1] eq "xBestIndex"} {
    set hdl [lindex $cmd end]
    interp alias {} $hdl {} ::srv::vt_hdl $hdl
  }
  set rc [catch {uplevel #0 $cmd} res]
  if {$hdl ne ""} { interp alias {} $hdl {} }
  switch -- $mode {
    r { send [list ret "t[u8 $res]"]; return }
    n {
      if {$rc || ![string is integer -strict $res]} { set res 0 }
      send [list ret "i[expr {int($res)}]"]
      return
    }
  }
  if {$rc} { send [list reterr [u8 $res]]; return }
  switch -- $mode {
    s { send [list ret "t[u8 $res]"] }
    i {
      if {[catch {vt_int $res wideinteger} v]} { send [list reterr [u8 $v]]; return }
      send [list ret "i$v"]
    }
    b - f {
      if {[catch {llength $res} e]} { send [list reterr [u8 $e]]; return }
      set out [list ret]
      foreach {k v} $res {
        set lk [string tolower $k]
        if {$mode eq "b"} {
          if {[catch {dict get {cost double orderby integer idxnum integer
            rows wideinteger use integer omit integer} $lk} what] == 0} {
            if {[catch {vt_int $v $what} v]} {
              lappend out error [u8 $v]
              break
            }
          }
        }
        if {$lk ni {cost orderby idxnum idxstr rows use omit constraint sql}} {
          set lk $k
        }
        lappend out [u8 $lk] [u8 $v]
      }
      send $out
    }
  }
}
# The handle xBestIndex's script gets ("bestindexN").
proc ::srv::vt_hdl {hdl args} {
  set subs {constraints orderby mask distinct in rhs_value collation}
  if {[llength $args] < 1} {
    error "wrong # args: should be \"$hdl SUB-COMMAND\""
  }
  set sub [::harness_prefix [lindex $args 0] $subs sub-command]
  set n [llength $args]
  if {[lsearch {constraints orderby mask distinct} $sub] >= 0 && $n != 1} {
    error "wrong # args: should be \"$hdl $sub\""
  }
  if {$sub eq "in" && $n != 3} {
    error "wrong # args: should be \"$hdl $sub INDEX BOOLEAN\""
  }
  if {$sub eq "rhs_value" && $n != 2 && $n != 3} {
    error "wrong # args: should be \"$hdl $sub INDEX ?DEFAULT?\""
  }
  if {$sub in {in rhs_value collation}} {
    set idx [lindex $args 1]
    if {![string is integer -strict $idx]} { error "expected integer but got \"$idx\"" }
  }
  switch -- $sub {
    constraints {
      set out {}
      foreach {op col usable} [lrange [::srv::call bestindex constraints] 1 end] {
        if {[string is integer -strict $op]} { set op [expr {int($op)}] }
        lappend out [list op $op column [expr {int($col)}] usable [expr {int($usable)}]]
      }
      return $out
    }
    orderby {
      set out {}
      foreach {col desc} [lrange [::srv::call bestindex orderby] 1 end] {
        lappend out [list column [expr {int($col)}] desc [expr {int($desc)}]]
      }
      return $out
    }
    mask - distinct { return [expr {wide([lindex [::srv::call bestindex $sub] 1])}] }
    in {
      set b [lindex $args 2]
      if {![string is boolean -strict $b]} { error "expected boolean value but got \"$b\"" }
      return [expr {int([lindex [::srv::call bestindex in $idx [expr {$b ? 1 : 0}]] 1])}]
    }
    rhs_value {
      set r [::srv::call bestindex rhs_value $idx]
      if {[lindex $r 0] eq "err"} { error [::harness_errname [lindex $r 1]] }
      set v [lindex $r 1]
      if {$v eq "n"} {
        return [expr {$n == 3 ? [lindex $args 2] : ""}]
      }
      return [fromu8 [string range $v 1 end]]
    }
    collation { return [fromu8 [lindex [::srv::call bestindex collation $idx] 1]] }
  }
}

# register_echo_module (test8.c): the module lives in the server (echo.c,
# and the port's in crates/tcltest); it reaches the interpreter with
# "tcl getvar NAME", "tcl lappend NAME VALUE", "tcl cmdexists NAME" and
# "tcl call CMD ARG...".
proc register_echo_module {args} {
  if {[llength $args] != 1} { error {wrong # args: should be "register_echo_module DB"} }
  ::harness_errname [lindex [::srv::call echomod [::harness_db [lindex $args 0]]] 1]
}
proc sqlite3_declare_vtab {args} {
  if {[llength $args] != 2} { error {wrong # args: should be "sqlite3_declare_vtab DB SQL"} }
  lassign $args db sql
  set r [::srv::call declarevtab [::harness_db $db] [::srv::u8 $sql]]
  if {[lindex $r 1] != 0} { error [::srv::fromu8 [lindex $r 2]] }
  return
}
proc ::srv::callback_tcl {r} {
  set op [lindex $r 1]
  if {$op eq "list"} { tcl_list $r; return }
  set args {}
  foreach a [lrange $r 2 end] { lappend args [fromu8 $a] }
  switch -- $op {
    getvar {
      set name ::[lindex $args 0]
      if {[catch {set $name} v]} { send [list ret n]; return }
      send [list ret "t[u8 $v]"]
    }
    lappend {
      lappend ::[lindex $args 0] [lindex $args 1]
      send [list ret n]
    }
    cmdexists {
      send [list ret "i[expr {[llength [info commands [lindex $args 0]]] > 0}]"]
    }
    call {
      if {[catch {uplevel #0 $args} res]} {
        send [list reterr [u8 $res]]
      } else {
        send [list ret "t[u8 $res]"]
      }
    }
  }
}

# load_static_extension (test1.c): the extensions of ext/misc that both
# servers have (server.c's list and crates/tcltest/src/ext).
proc load_static_extension {args} {
  if {[llength $args] < 2} {
    error {wrong # args: should be "load_static_extension DB NAME ..."}
  }
  set h [::harness_db [lindex $args 0]]
  foreach name [lrange $args 1 end] {
    set r [::srv::call loadext $h $name]
    if {[lindex $r 0] ne "ok"} { error "no such extension: $name" }
    set msg [lindex $r 2]
    if {([lindex $r 1] != 0 && [lindex $r 1] != 256) || $msg ne "n"} {
      error "initialization of $name failed: [::srv::fromu8 [string range $msg 1 end]]"
    }
  }
  return
}

# autoinstall_test_functions (test_func.c): the test functions are put in
# every connection opened afterwards (sqlite3_auto_extension), by the
# server (testfunc.c, and the port's crates/tcltest/src/testfunc.rs).
proc autoinstall_test_functions {} { ::srv::call autoinstall; return }
proc sqlite3_reset_auto_extension {} { ::srv::call resetautoext; return }
# test_decode's list, made as Tcl_ListObjAppendElement makes it.
proc ::srv::tcl_list {r} {
  set out {}
  foreach w [lrange $r 2 end] {
    lassign [value $w] t v
    switch -- $t {
      null { lappend out NULL }
      blob { binary scan $v H* h; lappend out "x'$h'" }
      default { lappend out $v }
    }
  }
  send [list ret "t[u8 $out]"]
}

# md5, md5-10x8, md5file, md5file-10x8 (test_md5.c), in the server.
proc ::harness_md5 {kind name text} {
  lindex [::srv::call md5 $kind [::srv::u8 $text]] 1
}
proc ::harness_md5file {kind name args} {
  if {[llength $args] != 1 && [llength $args] != 3} {
    error "wrong # args: should be \"$name FILENAME \[OFFSET AMT\]\""
  }
  set ofst 0; set amt 2147483647
  if {[llength $args] == 3} { lassign $args f ofst amt } else { set f [lindex $args 0] }
  set r [::srv::call md5file $kind $f $ofst $amt]
  if {[lindex $r 0] ne "ok"} { error "unable to open file \"$f\" for reading" }
  lindex $r 1
}
proc md5 {args} {
  if {[llength $args] != 1} { error "wrong # args: should be \"md5 TEXT\"" }
  ::harness_md5 0 md5 [lindex $args 0]
}
proc md5-10x8 {args} {
  if {[llength $args] != 1} { error "wrong # args: should be \"md5-10x8 TEXT\"" }
  ::harness_md5 1 md5-10x8 [lindex $args 0]
}
proc md5file {args} { ::harness_md5file 0 md5file {*}$args }
proc md5file-10x8 {args} { ::harness_md5file 1 md5file-10x8 {*}$args }

# sqlite3_backup (test_backup.c): CMDNAME is a command with the
# subcommands step, finish, remaining and pagecount.
proc sqlite3_backup {args} {
  if {[llength $args] != 5} {
    error {wrong # args: should be "sqlite3_backup CMDNAME DESTHANDLE DESTNAME SRCHANDLE SRCNAME"}
  }
  lassign $args cmd dest destname src srcname
  set r [::srv::call bk_init [::harness_db $dest] [::srv::u8 $destname] \
      [::harness_db $src] [::srv::u8 $srcname]]
  if {[lindex $r 0] ne "ok"} { error "sqlite3_backup_init() failed" }
  interp alias {} ::$cmd {} ::harness_backup_cmd $cmd [lindex $r 1]
  return $cmd
}
proc ::harness_backup_cmd {cmd id args} {
  set subs {step finish remaining pagecount}
  set sub [::harness_prefix [lindex $args 0] $subs option]
  set want [expr {$sub eq "step" ? 2 : 1}]
  if {[llength $args] != $want} {
    error "wrong # args: should be \"$cmd $sub[expr {$sub eq "step" ? " npage" : ""}]\""
  }
  switch -- $sub {
    step {
      set n [lindex $args 1]
      if {![string is integer -strict $n]} { error "expected integer but got \"$n\"" }
      return [::harness_errname [lindex [::srv::call bk $id step $n] 1]]
    }
    finish {
      interp alias {} ::$cmd {}
      return [::harness_errname [lindex [::srv::call bk $id finish] 1]]
    }
    default { return [lindex [::srv::call bk $id $sub] 1] }
  }
}

# decode_hexdb (test1.c): the bytes of a database written as dbtotxt
# writes it.  Pure TCL: the library is not involved.
proc decode_hexdb {args} {
  if {[llength $args] != 1} { error {wrong # args: should be "decode_hexdb HEXDB"} }
  set have 0; set n 0; set off 0
  foreach line [split [lindex $args 0] \n] {
    set line [string trimleft $line " \t"]
    if {!$have} {
      if {[scan $line "| size %d pagesize %d" n pgsz] != 2} continue
      if {$pgsz < 512 || $pgsz > 65536 || ($pgsz & ($pgsz - 1)) != 0} {
        error "bad 'pagesize' field"
      }
      set n [expr {($n + $pgsz - 1) & ~($pgsz - 1)}]
      if {$n < 512} { error "bad 'size' field" }
      set a [lrepeat $n 0]
      set have 1
      continue
    }
    if {[scan $line "| page %d offset %d" j k] == 2} { set off $k; continue }
    set x [scan $line "| %d: %x %x %x %x %x %x %x %x %x %x %x %x %x %x %x %x"]
    if {[llength $x] == 17 && [lindex $x 16] ne ""} {
      set k [expr {$off + [lindex $x 0]}]
      if {$k + 16 <= $n} {
        for {set ii 0} {$ii < 16} {incr ii} {
          lset a [expr {$k + $ii}] [expr {[lindex $x [expr {$ii + 1}]] & 0xff}]
        }
      }
    }
  }
  if {!$have} { return "" }
  binary format c* $a
}
