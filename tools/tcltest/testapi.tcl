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
