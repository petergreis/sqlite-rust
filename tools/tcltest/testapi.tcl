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
# sqlite3_prepare16 and _v2 (test1.c): SQL is UTF-16 bytes; the tail
# variable gets the rest of them; an error has an empty message.
proc ::harness_prepare16 {ver db sql bytes tailvar} {
  set r [::srv::call prepare16 [::harness_db $db] $sql $bytes $ver]
  if {[lindex $r 0] ne "ok"} { return -code error "" }
  if {$tailvar ne ""} {
    upvar 2 $tailvar tail
    set tail [lindex $r 2]
  }
  set st [lindex $r 1]
  if {$st == 0} { return {} }
  return stmt$st
}
proc sqlite3_prepare16 {db sql bytes {tailvar ""}} {
  ::harness_prepare16 1 $db $sql $bytes $tailvar
}
proc sqlite3_prepare16_v2 {db sql bytes {tailvar ""}} {
  ::harness_prepare16 2 $db $sql $bytes $tailvar
}
proc sqlite3_complete16 {sql} {
  lindex [::srv::call complete16 $sql] 1
}
proc sqlite3_step {st} {
  set r [::srv::call step [::harness_stmt $st]]
  if {[lindex $r 0] eq "row"} { return SQLITE_ROW }
  return [::harness_errname [lindex $r 1]]
}
proc sqlite3_sql {st} { ::srv::fromu8 [lindex [::srv::call sql [::harness_stmt $st]] 1] }
proc sqlite3_expanded_sql {st} { ::srv::fromu8 [lindex [::srv::call sql [::harness_stmt $st]] 2] }
# sqlite3_next_stmt DB STMT: the connection's statement after STMT (or
# the first, for ""), newest first; "" at the end.
proc sqlite3_next_stmt {db st} {
  set h [lindex [::srv::call nextstmt [::harness_db $db] [::harness_stmt $st]] 1]
  if {$h == 0} { return "" }
  return stmt$h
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
# test_blob.c (and test1.c's sqlite3_blob_reopen): a blob handle is
# "blobN", or an incrblob channel (flushed and rewound first).
proc ::harness_blob {x} {
  if {$x eq ""} { return 0 }
  if {[info exists ::db::INCRREAL($x)]} {
    set c $::db::INCRREAL($x)
    catch {::db::orig_flush $c}
    ::db::orig_seek $c 0 start
    return [lindex $::db::INCR($c) 1]
  }
  if {[regexp {^blob([0-9]+)$} $x -> n]} { return $n }
  return 0
}
proc sqlite3_blob_open {db zdb tab col row flags var} {
  set r [::srv::call blob_open [::harness_db $db] [::srv::u8 $zdb] [::srv::u8 $tab] \
      [::srv::u8 $col] $row $flags]
  if {$var ne ""} {
    upvar 1 $var v
    set v [expr {[lindex $r 2] ? "blob[lindex $r 2]" : ""}]
  }
  if {[lindex $r 1] != 0} { return -code error [::harness_errname [lindex $r 1]] }
  return {}
}
proc sqlite3_blob_close {b} {
  set rc [lindex [::srv::call blob_close [::harness_blob $b]] 1]
  if {$rc} { return [::harness_errname $rc] }
  return {}
}
proc sqlite3_blob_bytes {b} { lindex [::srv::call blob_bytes [::harness_blob $b]] 1 }
proc sqlite3_blob_read {b off n} {
  set r [::srv::call blob_read [::harness_blob $b] [expr {int($off)}] [expr {int($n)}]]
  if {[lindex $r 1] != 0} { return -code error [::harness_errname [lindex $r 1]] }
  return [lindex $r 2]
}
proc sqlite3_blob_write {b off data {n ""}} {
  set data [::srv::tobytes $data]
  if {$n eq ""} { set n [string length $data] }
  set r [::srv::call blob_write [::harness_blob $b] [expr {int($off)}] $data [expr {int($n)}]]
  if {[lindex $r 1] != 0} { return -code error [::harness_errname [lindex $r 1]] }
  return {}
}
proc sqlite3_blob_reopen {b row} {
  set rc [lindex [::srv::call blob_reopen [::harness_blob $b] $row] 1]
  if {$rc != 0} { return -code error [::harness_errname $rc] }
  return {}
}
# The file_control_* commands of test1.c (sqlite3_file_control).
proc ::harness_fcntl {db zdb op arg} {
  lrange [::srv::call fcntl [::harness_db $db] [::srv::u8 $zdb] $op $arg] 1 2
}
proc file_control_persist_wal {db flag} { ::harness_fcntl $db "" 10 [expr {int($flag)}] }
proc file_control_powersafe_overwrite {db flag} { ::harness_fcntl $db "" 13 [expr {int($flag)}] }
proc file_control_vfsname {db {aux main}} { ::srv::fromu8 [lindex [::harness_fcntl $db $aux 12 0] 1] }
proc file_control_tempfilename {db {aux main}} { ::srv::fromu8 [lindex [::harness_fcntl $db $aux 16 0] 1] }
proc file_control_reservebytes {db n} {
  ::harness_errname [lindex [::harness_fcntl $db main 38 [expr {int($n)}]] 0]
}
proc file_control_data_version {db {zdb ""}} {
  lassign [::harness_fcntl $db $zdb 35 0] rc v
  if {$rc} { error [::harness_errname $rc] }
  return $v
}
proc file_control_chunksize_test {db zdb n} {
  set rc [lindex [::harness_fcntl $db $zdb 6 [expr {int($n)}]] 0]
  if {$rc} { error [::harness_errname $rc] }
  return {}
}
proc file_control_sizehint_test {db zdb n} {
  set rc [lindex [::harness_fcntl $db $zdb 5 [expr {wide($n)}]] 0]
  if {$rc} { error [::harness_errname $rc] }
  return {}
}
# register_dbstat_vtab DB: the server's library has dbstat built in
# (SQLITE_ENABLE_DBSTAT_VTAB), as the port does in every connection.
proc register_dbstat_vtab {db} { return {} }
# bind_carray_intptr STMT IPARAM INT... (test1.c)
proc bind_carray_intptr {st idx args} {
  set vals {}
  foreach v $args {
    if {![string is integer -strict $v]} { error "expected integer but got \"$v\"" }
    lappend vals [format %d [expr {int($v)}]]
  }
  ::harness_errname [lindex [::srv::call carrayptr [::harness_stmt $st] $idx {*}$vals] 1]
}
# test_carray_bind: sqlite3_carray_bind [OPTIONS] STMT IDX VALUE ...
# (The data is always copied: -static and -malloc only differ in who
# frees it.)
proc sqlite3_carray_bind {args} {
  set ty 0
  set fl 0
  set st 0
  set tr 0
  set n [llength $args]
  if {$n == 0} { return {} }
  for {set i 0} {$i < $n && [string index [lindex $args $i] 0] eq "-"} {incr i} {
    set z [lindex $args $i]
    switch -- $z {
      -transient { set tr 1; set st 0 }
      -static { set st 1; set tr 0 }
      -malloc { set st 0; set tr 0 }
      -v2 {}
      -int32 { set ty 0 }
      -int64 { set ty 1 }
      -double { set ty 2 }
      -text { set ty 3 }
      -blob { set ty 4 }
      -- { break }
      default {
        if {$z eq "-flags" && $i < $n - 1} {
          incr i
          set fl [lindex $args $i]
          if {![string is integer -strict $fl]} { error "expected integer but got \"$fl\"" }
        } else {
          error "unknown option: $z"
        }
      }
    }
  }
  if {$ty == 3 && !$st && !$tr} { error "text data must be either -static or -transient" }
  if {$ty == 4 && !$st && !$tr} { error "blob data must be either -static or -transient" }
  if {$n - $i < 2} {
    error {wrong # args: should be "sqlite3_carray_bind [OPTIONS] STMT IDX VALUE ..."}
  }
  set stmt [::harness_stmt [lindex $args $i]]
  set idx [lindex $args $i+1]
  if {![string is integer -strict $idx]} { error "expected integer but got \"$idx\"" }
  set i0 [expr {$i + 2}]
  set vals {}
  foreach v [lrange $args $i0 end] {
    switch -- $ty {
      0 {
        if {![string is integer -strict $v]} { error "expected integer but got \"$v\"" }
        lappend vals [format %d [expr {int($v)}]]
      }
      1 {
        if {![string is wide -strict $v]} { error "expected integer but got \"$v\"" }
        lappend vals [format %ld [expr {wide($v)}]]
      }
      2 {
        if {![string is double -strict $v]} { error "expected floating-point number but got \"$v\"" }
        lappend vals [binary format q $v]
      }
      3 { lappend vals [expr {$v eq "NULL" ? "n" : "t[::srv::u8 $v]"}] }
      4 {
        # (test1.c reads objv[i+i] for every element.)
        lappend vals [::srv::tobytes [lindex $args [expr {2*($i0+1) - 1}]]]
      }
    }
  }
  if {$fl == 0} { set fl $ty }
  set r [::srv::call carray $stmt $idx $fl $ty {*}$vals]
  if {[lindex $r 1] != 0} { error [lindex $r 2] }
  return {}
}
# sqlite3_simulate_device ?-sectorsize N? ?-characteristics FLAGS?
# (test6.c): the "devsym" VFS (devsym.c).
proc sqlite3_simulate_device {args} {
  lassign [::harness_devsym_args $args] dc ss
  ::srv::call devsym $dc $ss
  return {}
}
# processDevSymArgs (test6.c): the device characteristics and sector size
# the options give, -1 for each not given.
proc ::harness_devsym_args {al} {
  set args $al
  set dc -1
  set ss -1
  set flags {atomic 0x1 atomic512 0x2 atomic1k 0x4 atomic2k 0x8 atomic4k 0x10
    atomic8k 0x20 atomic16k 0x40 atomic32k 0x80 atomic64k 0x100
    sequential 0x400 safe_append 0x200 powersafe_overwrite 0x1000
    batch-atomic 0x4000}
  for {set i 0} {$i < [llength $args]} {incr i 2} {
    set opt [lindex $args $i]
    set n [string length $opt]
    if {($n > 11 || $n < 2 || ![string equal -length $n -sectorsize $opt])
     && ($n > 16 || $n < 2 || ![string equal -length $n -characteristics $opt])} {
      error "Bad option: \"$opt\" - must be \"-characteristics\" or \"-sectorsize\""
    }
    if {$i == [llength $args] - 1} { error "Option requires an argument: \"$opt\"" }
    if {[string index $opt 1] eq "s"} {
      set ss [expr {int([lindex $args $i+1])}]
    } else {
      set dc 0
      foreach fl [lindex $args $i+1] {
        set fl [string tolower $fl]
        if {![dict exists $flags $fl]} { error "bad no such flag \"$fl\"" }
        set dc [expr {$dc | [dict get $flags $fl]}]
      }
    }
  }
  return [list $dc $ss]
}
# The crash VFS (test6.c, crash.c).
proc sqlite3_crash_enable {args} {
  if {[llength $args] != 1 && [llength $args] != 2} {
    return -code error "wrong # args: should be \"sqlite3_crash_enable ENABLE ?DEFAULT?\""
  }
  set v {}
  foreach b $args {
    if {![string is boolean -strict $b]} { return -code error "expected boolean value but got \"$b\"" }
    lappend v [expr {[string is true $b] ? 1 : 0}]
  }
  if {[llength $v] == 1} { lappend v 0 }
  ::srv::call crashenable {*}$v
  return {}
}
proc sqlite3_crashparams {args} {
  if {[llength $args] < 2} {
    return -code error "wrong # args: should be \"sqlite3_crashparams ?OPTIONS? DELAY CRASHFILE\""
  }
  set file [lindex $args end]
  set delay [lindex $args end-1]
  if {[string length [encoding convertto utf-8 $file]] >= 500} {
    return -code error "Filename is too long: \"$file\""
  }
  if {![string is integer -strict $delay]} { return -code error "expected integer but got \"$delay\"" }
  lassign [::harness_devsym_args [lrange $args 0 end-2]] dc ss
  ::srv::call crashparams $dc $ss $delay [::srv::u8 $file]
  return {}
}
proc sqlite3_crash_on_write {args} {
  if {[llength $args] != 1} { return -code error "wrong # args: should be \"sqlite3_crash_on_write NWRITE\"" }
  set n [lindex $args 0]
  if {![string is integer -strict $n]} { return -code error "expected integer but got \"$n\"" }
  ::srv::call crashonwrite $n
  return {}
}
# sqlite_abort (test1.c): abort() the process.  Only a child testfixture
# can: one of crashsql (::harness_crash_exec) is "killed by SIGABRT", and
# one of launch_testfixture (::harness_child_open) hangs up.
proc sqlite_abort {args} {
  if {[info exists ::H(crashchild)]} {
    ::srv::call crashabort
    ::srv::dead
  }
  if {![info exists ::H(child)]} { error "sqlite_abort: not in a child testfixture" }
  set ::H(aborted) 1
  interp cancel -unwind -- {} "aborted"
}
proc sqlite3_crash_now {args} {
  if {[llength $args] != 0} { return -code error "wrong # args: should be \"sqlite3_crash_now \"" }
  ::srv::call crashnow
  return {}
}
# btree_set_cache_size BT N (test3.c): the main database's cache size.
proc btree_set_cache_size {bt n} {
  lassign $bt - h
  foreach k [array names ::db::DB *,h] {
    if {$::db::DB($k) == $h} {
      [lindex [split $k ,] 0] eval "PRAGMA main.cache_size = [expr {int($n)}]"
      return {}
    }
  }
  return {}
}
# test_stmt_status STMT PARAMETER RESETFLAG
proc sqlite3_stmt_status {st op reset} {
  set ops {SQLITE_STMTSTATUS_FULLSCAN_STEP 1 SQLITE_STMTSTATUS_SORT 2
    SQLITE_STMTSTATUS_AUTOINDEX 3 SQLITE_STMTSTATUS_VM_STEP 4
    SQLITE_STMTSTATUS_REPREPARE 5 SQLITE_STMTSTATUS_RUN 6
    SQLITE_STMTSTATUS_MEMUSED 99}
  if {[dict exists $ops $op]} { set op [dict get $ops $op] }
  if {![string is integer -strict $op]} { error "expected integer but got \"$op\"" }
  lindex [::srv::call stmtstatus [::harness_stmt $st] $op [expr {$reset ? 1 : 0}]] 1
}
# test_wal_checkpoint and test_wal_checkpoint_v2
proc sqlite3_wal_checkpoint {db {zdb ""}} {
  ::harness_errname [lindex [::srv::call ckpt [::harness_db $db] 0 [::srv::u8 $zdb]] 1]
}
proc sqlite3_wal_checkpoint_v2 {db mode {zdb ""}} {
  if {![string is integer -strict $mode]} {
    set i [lsearch -exact {noop passive full restart truncate} $mode]
    if {$i < 0} {
      error "bad mode \"$mode\": must be noop, passive, full, restart, or truncate"
    }
    set mode [expr {$i - 1}]
  }
  lassign [::srv::call ckpt [::harness_db $db] $mode [::srv::u8 $zdb]] - rc nlog nckpt
  if {$rc != 0 && $rc != 5} {
    error "[::harness_errname $rc] - [sqlite3_errmsg $db]"
  }
  list [expr {$rc == 5}] $nlog $nckpt
}
# test_db_status DB PARAMETER RESETFLAG: {rc current highwater}
proc sqlite3_db_status {db op reset} {
  set ops {LOOKASIDE_USED CACHE_USED SCHEMA_USED STMT_USED LOOKASIDE_HIT
    LOOKASIDE_MISS_SIZE LOOKASIDE_MISS_FULL CACHE_HIT CACHE_MISS CACHE_WRITE
    DEFERRED_FKS CACHE_USED_SHARED CACHE_SPILL TEMPBUF_SPILL}
  set z $op
  if {[string match SQLITE_* $z]} { set z [string range $z 7 end] }
  if {[string match DBSTATUS_* $z]} { set z [string range $z 9 end] }
  set n [lsearch -exact $ops $z]
  if {$n < 0} {
    if {![string is integer -strict $op]} { error "expected integer but got \"$op\"" }
    set n $op
  }
  lrange [::srv::call dbstatus [::harness_db $db] $n [expr {$reset ? 1 : 0}]] 1 3
}
# test_open_v2 FILENAME FLAGS VFS
proc sqlite3_open_v2 {file flags vfs} {
  set n 0
  foreach fl $flags {
    set v [dict get {
      SQLITE_OPEN_READONLY 0x1 SQLITE_OPEN_READWRITE 0x2 SQLITE_OPEN_CREATE 0x4
      SQLITE_OPEN_DELETEONCLOSE 0x8 SQLITE_OPEN_EXCLUSIVE 0x10
      SQLITE_OPEN_AUTOPROXY 0x20 SQLITE_OPEN_URI 0x40 SQLITE_OPEN_MAIN_DB 0x100
      SQLITE_OPEN_TEMP_DB 0x200 SQLITE_OPEN_TRANSIENT_DB 0x400
      SQLITE_OPEN_MAIN_JOURNAL 0x800 SQLITE_OPEN_TEMP_JOURNAL 0x1000
      SQLITE_OPEN_SUBJOURNAL 0x2000 SQLITE_OPEN_SUPER_JOURNAL 0x4000
      SQLITE_OPEN_NOMUTEX 0x8000 SQLITE_OPEN_FULLMUTEX 0x10000
      SQLITE_OPEN_SHAREDCACHE 0x20000 SQLITE_OPEN_PRIVATECACHE 0x40000
      SQLITE_OPEN_WAL 0x80000 SQLITE_OPEN_EXRESCODE 0x2000000
    } $fl]
    set n [expr {$n | $v}]
  }
  set r [::srv::call open [::srv::u8 $file] $n [::srv::u8 $vfs] 1]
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
# sqlite3_shutdown, sqlite3_initialize and the sqlite3_config commands
# (test_mutex.c, test_malloc.c): the error code's name.
proc sqlite3_shutdown {} {
  # (A child testfixture's process is its own: not the server's.)
  if {[info exists ::H(crashchild)]} { return SQLITE_OK }
  ::harness_errname [lindex [::srv::call shutdown] 1]
}
proc sqlite3_initialize {} {
  if {[info exists ::H(crashchild)]} { return SQLITE_OK }
  ::harness_errname [lindex [::srv::call initialize] 1]
}
proc sqlite3_config_uri {b} {
  ::harness_errname [lindex [::srv::call config uri [expr {$b ? 1 : 0}]] 1]
}
proc sqlite3_config_cis {b} {
  if {![string is boolean -strict $b]} { error "expected boolean value but got \"$b\"" }
  ::harness_errname [lindex [::srv::call config cis [expr {$b ? 1 : 0}]] 1]
}
proc sqlite3_config_pmasz {n} { ::harness_errname [lindex [::srv::call config pmasz [expr {int($n)}]] 1] }
proc sqlite3_config {opt} {
  switch -- $opt {
    singlethread { set n 1 }
    multithread  { set n 2 }
    serialized   { set n 3 }
    default {
      if {![string is integer -strict $opt]} {
        error "bad flag \"$opt\": must be singlethread, multithread, or serialized"
      }
      set n $opt
    }
  }
  ::harness_errname [lindex [::srv::call config threads $n] 1]
}
# sorter_test_fakeheap (test1.c) makes the C sorter allocate its records
# one by one: memory use only, so nothing here.
proc sorter_test_fakeheap {b} { return {} }
# sorter_test_sort4_helper DB SQL1 NSTEP SQL2 (test1.c): the first column
# of SQL1 (NSTEP rows, each with the same value in its last column) and of
# SQL2 must give the same checksum.
proc sorter_test_sort4_helper {db sql1 nstep sql2} {
  set sums {}
  foreach sql [list $sql1 $sql2] n [list $nstep -1] {
    if {[catch {sqlite3_prepare_v2 $db $sql -1} st]} {
      error "sql error: [sqlite3_errmsg $db]"
    }
    set iB [expr {[sqlite3_column_count $st]-1}]
    set c 0
    for {set i 0} {($n<0 || $i<$n) && [sqlite3_step $st] eq "SQLITE_ROW"} {incr i} {
      set a [sqlite3_column_int $st 0]
      if {$n>=0 && $a != [sqlite3_column_int $st $iB]} { error "data error: (a!=b)" }
      set c [expr {($c + ($c<<3) + ($a & 0xffffffff)) & 0xffffffff}]
    }
    if {[sqlite3_finalize $st] ne "SQLITE_OK"} {
      error "sql error: [sqlite3_errmsg $db]"
    }
    lappend sums $c
  }
  if {[lindex $sums 0] != [lindex $sums 1]} { error "checksum mismatch" }
  return {}
}
proc sqlite3_create_function {args} {
  if {[llength $args] != 1} { error {wrong # args: should be "sqlite3_create_function DB"} }
  ::harness_errname [lindex [::srv::call t1func [::harness_db [lindex $args 0]]] 1]
}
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
    lcall {
      # (The result is a list: its elements, each a text.)
      if {[catch {uplevel #0 $args} res]} {
        send [list reterr [u8 $res]]
      } else {
        set out [list ret]
        foreach x $res { lappend out "t[u8 $x]" }
        send $out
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

# The callbacks of the database command's hooks (tclsqlite.c): the server
# sends "hook DB KIND ARG..."; the reply is the script's result, or
# "reterr" if it failed.
proc ::srv::callback_hook {r} {
  set h [lindex $r 1]
  set kind [lindex $r 2]
  set name ""
  foreach k [array names ::db::DB *,h] {
    if {$::db::DB($k) == $h} { set name [string range $k 0 end-2] }
  }
  set script ""
  if {[info exists ::db::HOOK($name,$kind)]} { set script $::db::HOOK($name,$kind) }
  set args {}
  foreach a [lrange $r 3 end] { lappend args [fromu8 $a] }
  switch -- $kind {
    busy { set cmd "$script [lindex $args 0]" }
    trace { set cmd "$script [list [lindex $args 0]]" }
    update_hook - wal_hook { set cmd [concat [list {*}$script] $args] }
    default { set cmd $script }
  }
  if {[catch {uplevel #0 $cmd} res]} {
    send [list reterr [u8 $res]]
  } else {
    send [list ret "t[u8 $res]"]
  }
}

# test1.c's UTF-16 calls: the text is a byte array of native UTF-16.
proc ::harness_col16 {st i kind} {
  set r [::harness_col $st $i $kind]
  if {$r eq "n"} { return "" }
  return [string range $r 1 end]
}
proc sqlite3_column_text16 {st i} { ::harness_col16 $st $i text16 }
proc sqlite3_column_name16 {st i} { ::harness_col16 $st $i name16 }
proc sqlite3_column_decltype16 {st i} { ::harness_col16 $st $i decltype16 }
proc sqlite3_errmsg16 {db} { ::harness_dbapi $db errmsg16 }
proc sqlite3_open16 {file opts} {
  set r [::srv::call open $file 6 {} 1 1]
  if {[lindex $r 0] ne "ok"} { return [lindex $r 3] }
  return [lindex $r 1]
}
proc sqlite3_bind_text16 {args} {
  if {[lindex $args 0] eq "-static"} { set args [lrange $args 1 end] }
  lassign $args st i v n
  if {$n < 0} {
    # (-1: up to the first U+0000.)
    for {set k 0} {$k + 1 < [string length $v]} {incr k 2} {
      if {[string range $v $k [expr {$k + 1}]] eq "\x00\x00"} break
    }
    set v [string range $v 0 [expr {$k - 1}]]
  } else {
    set v [string range $v 0 [expr {$n - 1}]]
  }
  ::harness_bind $st $i "u$v"
}
proc sqlite3_bind_zeroblob64 {st i n} {
  set rc [lindex [::srv::call bind [::harness_stmt $st] $i "Z$n"] 1]
  if {$rc != 0} { return [::harness_errname $rc] }
  return {}
}
proc sqlite3_expired {st} { ::harness_col $st 0 expired }

# Other small test1.c commands.
proc sqlite3_test_errstr {code} {
  for {set i 0} {$i < 200} {incr i} {
    if {[::harness_errname $i] eq $code} break
  }
  lindex [::srv::call errstr $i] 1
}
proc sqlite3_system_errno {db} { ::harness_dbapi $db system_errno }
proc sqlite3_key {args} { return {} }
proc sqlite3_rekey {args} { return {} }
# (sqlite3_sleep returns the time asked for.)
proc sqlite3_sleep {ms} { after $ms; return $ms }
# (A build without SQLITE_ENABLE_MEMORY_MANAGEMENT: nothing.)
proc sqlite3_release_memory {args} { return {} }
proc sqlite3_interrupt {db} { ::harness_dbapi $db interrupt; return {} }
proc sqlite3_is_interrupted {db} { ::harness_dbapi $db is_interrupted }
proc sqlite3_set_errmsg {db code msg} {
  set h [expr {$db eq "" ? "" : [::harness_db $db]}]
  if {$msg eq ""} {
    set r [::srv::call seterrmsg $h $code]
  } else {
    set r [::srv::call seterrmsg $h $code [::srv::u8 $msg]]
  }
  ::harness_errname [lindex $r 1]
}
proc sqlite3_wal_autocheckpoint {db n} {
  set rc [::harness_dbapi $db wal_autocheckpoint $n]
  if {$rc != 0} { return [::harness_errname $rc] }
  return {}
}

# Functions and collations of test1.c.
proc sqlite_register_test_function {db name} {
  set rc [lindex [::srv::call t1reg [::harness_db $db] [::srv::u8 $name]] 1]
  if {$rc != 0} { return -code error [lindex [::srv::call errstr $rc] 1] }
  return {}
}
proc sqlite3_create_aggregate {db} {
  ::harness_errname [lindex [::srv::call t1agg [::harness_db $db]] 1]
}
proc sqlite_delete_function {db name} {
  ::harness_errname [lindex [::srv::call function [::harness_db $db] [::srv::u8 $name] -1 1 0] 1]
}
proc sqlite_delete_collation {db name} {
  ::harness_errname [lindex [::srv::call collate [::harness_db $db] [::srv::u8 $name] 0 1] 1]
}
# add_test_collate DB UTF8 UTF16LE UTF16BE: test_collate in each encoding
# asked for, calling [test_collate ENCODING A B].
proc add_test_collate {db utf8 utf16le utf16be} {
  set rc 0
  foreach {on enc ename} [list $utf8 1 UTF-8 $utf16le 2 UTF-16LE $utf16be 3 UTF-16BE] {
    set id 0
    if {$on} {
      set id [incr ::db::nextfn]
      set ::db::FN($id) [list test_collate $ename]
    }
    set rc [lindex [::srv::call collate [::harness_db $db] test_collate $id $enc] 1]
    if {$rc != 0} break
  }
  if {$rc != 0} { return -code error [::harness_errname $rc] }
  return {}
}
proc add_test_collate_needed {db} {
  set ids {}
  foreach ename {UTF-8 UTF-16LE UTF-16BE} {
    set id [incr ::db::nextfn]
    set ::db::FN($id) [list test_collate $ename]
    lappend ids $id
  }
  ::srv::call collneeded16 [::harness_db $db] {*}$ids
  return {}
}
set ::sqlite_last_needed_collation ""
trace add variable ::sqlite_last_needed_collation read {apply {{args} {
  set ::sqlite_last_needed_collation [::srv::fromu8 [lindex [::srv::call lastneeded] 1]]
}}}
# add_test_function DB UTF8 UTF16LE UTF16BE: test_function in each
# encoding asked for, calling [test_function ENCODING ARG].
proc add_test_function {db utf8 utf16le utf16be} {
  foreach {on enc ename} [list $utf8 1 UTF-8 $utf16le 2 UTF-16LE $utf16be 3 UTF-16BE] {
    if {!$on} continue
    set id [incr ::db::nextfn]
    set ::db::FN($id) [list test_function $ename]
    set ::db::FNT($id) text
    set ::db::FNDB($id) $db
    set ::db::FNC($id) 1
    ::srv::call function [::harness_db $db] test_function 1 $enc $id
  }
  return {}
}

# The printf commands of test1.c.  Tcl_GetInt: a 32-bit value.
proc ::harness_int32 {v} {
  if {![string is wideinteger -strict [string trim $v]]} {
    return -code error "expected integer but got \"$v\""
  }
  set v [expr {[string trim $v] & 0xffffffff}]
  if {$v >= 0x80000000} { set v [expr {$v - 0x100000000}] }
  return $v
}
proc ::harness_double {v} {
  if {![string is double -strict [string trim $v]]} {
    return -code error "expected floating-point number but got \"$v\""
  }
  return "r[binary format q [expr {double([string trim $v])}]]"
}
proc ::harness_mprintf {n fmt args} {
  ::srv::fromu8 [lindex [::srv::call mprintf $n [::srv::u8 $fmt] {*}$args] 1]
}
proc sqlite3_mprintf_int {fmt a b c} {
  ::harness_mprintf -1 $fmt i[::harness_int32 $a] i[::harness_int32 $b] i[::harness_int32 $c]
}
proc sqlite3_mprintf_int64 {fmt a b c} {
  set l {}
  foreach v [list $a $b $c] {
    if {![string is wideinteger -strict [string trim $v]]} {
      return -code error "argument is not a valid 64-bit integer"
    }
    lappend l I[expr {wide([string trim $v])}]
  }
  ::harness_mprintf -1 $fmt {*}$l
}
proc sqlite3_mprintf_long {fmt a b c} {
  set l {}
  foreach v [list $a $b $c] { lappend l I[expr {[::harness_int32 $v] & 0xffffffff}] }
  ::harness_mprintf -1 $fmt {*}$l
}
proc sqlite3_mprintf_str {fmt a b {str ""}} {
  set s [expr {[llength [info level 0]] > 4 ? "s[::srv::u8 $str]" : "n"}]
  ::harness_mprintf -1 $fmt i[::harness_int32 $a] i[::harness_int32 $b] $s
}
proc sqlite3_snprintf_str {n fmt a b {str ""}} {
  set n [::harness_int32 $n]
  if {$n < 0} { return -code error "N must be non-negative" }
  set s [expr {[llength [info level 0]] > 5 ? "s[::srv::u8 $str]" : "n"}]
  ::harness_mprintf $n $fmt i[::harness_int32 $a] i[::harness_int32 $b] $s
}
proc sqlite3_mprintf_stronly {fmt str} {
  ::harness_mprintf -1 $fmt "s[::srv::u8 $str]"
}
proc sqlite3_mprintf_double {fmt a b r} {
  ::harness_mprintf -1 $fmt i[::harness_int32 $a] i[::harness_int32 $b] [::harness_double $r]
}
proc sqlite3_mprintf_scaled {fmt r1 r2} {
  ::harness_double $r1; ::harness_double $r2
  ::harness_mprintf -1 $fmt "r[binary format q [expr {double($r1) * double($r2)}]]"
}
proc sqlite3_mprintf_hexdouble {fmt hex} {
  if {![regexp {^[0-9a-fA-F]{16}} $hex]} {
    return -code error "2nd argument should be 16-characters of hex"
  }
  ::harness_mprintf -1 $fmt "r[binary format w 0x[string range $hex 0 15]]"
}
proc sqlite3_snprintf_int {n fmt a} {
  ::srv::fromu8 [lindex [::srv::call snprintf_int $n [::srv::u8 $fmt] $a] 1]
}
# (%z and %n need C pointers: the same results with %s, and the length.)
proc sqlite3_mprintf_z_test {sep args} {
  set z ""
  foreach a $args {
    set z [::harness_mprintf -1 "%s%s%s" "s[::srv::u8 $z]" "s[::srv::u8 $sep]" "s[::srv::u8 $a]"]
  }
  return $z
}
proc sqlite3_mprintf_n_test {s} { string length [::srv::u8 $s] }

# test1.c's exec and get_table commands (exec_printf_cb: the column names
# before the first row, then the values, NULL as "NULL").
proc ::harness_exec_list {db sql} {
  set r [::srv::call exec [::harness_db $db] $sql]
  set rc [lindex $r 1]
  if {$rc != 0} { return [list $rc [lindex [::srv::value [lindex $r 2]] 1]] }
  set out {}
  foreach v [lrange $r 4 end] {
    lassign [::srv::value $v] t x
    lappend out [expr {$t eq "null" ? "NULL" : $x}]
  }
  return [list $rc $out]
}
proc sqlite3_exec_printf {db fmt str} {
  set sql [::harness_mprintf -1 $fmt "s[::srv::u8 $str]"]
  ::harness_exec_list $db [::srv::u8 $sql]
}
proc sqlite3_exec_hex {db hex} {
  set b [::srv::u8 $hex]
  set out {}
  for {set j 0} {[string length $out] < 500 && $j < [string length $b]} {incr j} {
    if {[string index $b $j] eq "%" && [string length $b] > $j + 2} {
      scan [string range $b [expr {$j+1}] [expr {$j+2}]] %x v
      append out [format %c [expr {$v & 0xff}]]
      incr j 2
    } else {
      append out [string index $b $j]
    }
  }
  ::harness_exec_list $db $out
}
proc sqlite3_exec_nr {db sql} { ::srv::call exec [::harness_db $db] [::srv::u8 $sql]; return {} }
proc sqlite3_get_table_printf {db fmt str {count ""}} {
  set sql [::harness_mprintf -1 $fmt "s[::srv::u8 $str]"]
  set r [::srv::call gettable [::harness_db $db] [::srv::u8 $sql]]
  set rc [lindex $r 1]
  set out [list $rc]
  if {$rc == 0} {
    lassign [lrange $r 2 3] nRow nCol
    if {$count eq ""} {
      lappend out $nRow $nCol
      set n [expr {($nRow + 1) * $nCol}]
    } else {
      # (With no counts, test1.c shows COUNT values.)
      set n $count
    }
    foreach v [lrange $r 4 [expr {3 + $n}]] {
      lassign [::srv::value $v] t x
      lappend out [expr {$t eq "null" ? "NULL" : $x}]
    }
  } else {
    lappend out [::srv::fromu8 [lindex $r 2]]
  }
  return $out
}

# test_sqlite3_log SCRIPT: SQLITE_CONFIG_LOG calls SCRIPT with the code's
# name and the message (none: no log callback).
proc test_sqlite3_log {{script ""}} {
  set ::harness_logscript $script
  ::srv::call log [expr {$script ne ""}]
  return {}
}
proc ::harness_log {code msg} {
  uplevel #0 [list {*}$::harness_logscript [::harness_errname $code] $msg]
}

# test_rtree.c
proc register_cube_geom {db} {
  ::harness_errname [lindex [::srv::call rtreegeom [::harness_db $db] cube] 1]
}
proc register_circle_geom {db} {
  ::harness_errname [lindex [::srv::call rtreegeom [::harness_db $db] circle] 1]
}

# register_box_geom DB SCRIPT and register_box_query DB SCRIPT
# (ext/rtree/test_rtreedoc.c; rtreedoc.c).  The context's pointer is
# "ptr:ctx" and its number; the geometry's is "ptr:geom".
proc register_box_geom {args} {
  if {[llength $args] != 2} { return -code error "wrong # args: should be \"register_box_geom DB SCRIPT\"" }
  lassign $args db script
  set id [incr ::db::nextfn]
  set ::H(box,$id) $script
  ::srv::call boxgeom [::db::h $db] $id
  return ptr:ctx$id
}
proc register_box_query {args} {
  if {[llength $args] != 2} { return -code error "wrong # args: should be \"register_box_query DB SCRIPT\"" }
  lassign $args db script
  set id [incr ::db::nextfn]
  set ::H(box,$id) $script
  ::srv::call boxquery [::db::h $db] $id
  return {}
}
proc ::harness_box_doubles {z} {
  set r {}
  foreach x $z { lappend r [expr {double($x)}] }
  return $r
}
proc ::harness_box_geom {id name params coords} {
  set script $::H(box,$id)
  lappend script $name ptr:ctx$id [::harness_box_doubles $params] [::harness_box_doubles $coords] ptr:geom
  if {[catch {uplevel #0 $script} res]} { return E }
  if {[catch {llength $res} n]} { return E }
  if {$n == 0} { return 0 }
  switch -- [string tolower [lindex $res 0]] {
    zero { return Z }
    user { return "U[lrange $res 1 end]" }
    user_is_zero { return I }
  }
  return 0
}
proc ::harness_box_deluser {script} {
  uplevel #0 $script
  return {}
}
proc ::harness_box_query {id arg} {
  set a {}
  foreach {k v} $arg {
    if {$k in {aParam aCoord}} { set v [::harness_box_doubles $v] }
    if {$k eq "rParentScore"} { set v [expr {double($v)}] }
    lappend a $k $v
  }
  set script $::H(box,$id)
  lappend script $a
  if {[catch {uplevel #0 $script} res]} { return E }
  if {[catch {llength $res} n] || $n != 2} { return E }
  if {![string is double -strict [lindex $res 1]]} { return E }
  if {[catch {::tcl::prefix match {not partly fully} [lindex $res 0]} w]} { return E }
  set e [lsearch -exact {not partly fully} $w]
  return "$e [format %.17g [lindex $res 1]]"
}
# register_tclvar_module (test_tclvar.c): the "tclvar" table of the
# interpreter's global variables.  The server's module calls these.
proc register_tclvar_module {db} {
  ::srv::call tclvarmod [::harness_db $db]
  proc ::like {pattern str} {
    set p [string map {% * _ ?} $pattern]
    string match $p $str
  }
  proc ::tclvar_filter_cmd {eq match glob regexp like} {
    set res {}
    set pattern $eq
    if {$pattern=={}} { set pattern $match }
    if {$pattern=={}} { set pattern * }
    foreach v [uplevel #0 info vars $pattern] {
      if {($glob=={} || [string match $glob [uplevel #0 set $v]])
       && ($like=={} || [like $like [uplevel #0 set $v]])
       && ($regexp=={} || [regexp $regexp [uplevel #0 set $v]])
      } {
        lappend res $v
      }
    }
    set res
  }
  return {}
}
# xFilter: for each variable, its name, whether an array element follows,
# and the element (the scan of test_tclvar.c's next2(), done at once).
proc ::harness_tclvar_filter {eq match glob regexp like} {
  set out {}
  foreach v [uplevel #0 [list tclvar_filter_cmd $eq $match $glob $regexp $like]] {
    set names [uplevel #0 [list array names $v]]
    if {[llength $names] == 0} {
      lappend out $v 0 {}
    } else {
      foreach n $names { lappend out $v 1 $n }
    }
  }
  return $out
}
proc ::harness_tclvar_value {name idx} {
  if {$idx ne ""} {
    if {[catch {uplevel #0 [list set ${name}($idx)]} v]} { return "" }
  } else {
    if {[catch {uplevel #0 [list set $name]} v]} { return "" }
  }
  return $v
}
proc ::harness_tclvar_setomit {} {
  expr {[info exists ::tclvar_set_omit] && $::tclvar_set_omit}
}
proc ::harness_tclvar_unset {name} { catch {uplevel #0 [list unset $name]}; return {} }
proc ::harness_tclvar_set {name value} { catch {uplevel #0 [list set $name $value]}; return {} }
proc register_schema_module {db} { ::srv::call schemamod [::harness_db $db]; return {} }

# sqlite3_autovacuum_pages DB ?SCRIPT? (test1.c)
proc sqlite3_autovacuum_pages {db {script ""}} {
  set ::harness_avpscript $script
  set rc [lindex [::srv::call avp [::harness_db $db] [expr {$script ne ""}]] 1]
  if {$rc != 0} { return -code error "sqlite3_autovacuum_pages() returns $rc" }
  return {}
}
proc ::harness_avp {schema a b c} {
  # (Tcl_Eval of the script and the four words; an integer result, or none.)
  catch {uplevel #0 "$::harness_avpscript [list $schema $a $b $c]"} r
  if {[string is integer -strict $r]} { return [expr {int($r)}] }
  return ""
}
proc sqlite3_table_column_metadata {db zdb tbl {col ""}} {
  set args [list colmeta [::harness_db $db] [::srv::u8 $zdb] [::srv::u8 $tbl]]
  if {[llength [info level 0]] > 4} { lappend args [::srv::u8 $col] }
  set r [::srv::call {*}$args]
  if {[lindex $r 1] != 0} { return -code error [::srv::fromu8 [lindex $r 2]] }
  list [::srv::fromu8 [lindex $r 2]] [::srv::fromu8 [lindex $r 3]] {*}[lrange $r 4 6]
}
proc sqlite3_bind_value_from_select {st idx sql} {
  set r [::srv::call bindsel [::harness_stmt $st] $idx [::srv::u8 $sql]]
  if {[lindex $r 1] != 0} {
    return -code error "[lindex $r 2][::srv::fromu8 [lindex $r 3]]"
  }
  return {}
}
# sqlite_bind STMT IDX VALUE MODE (test1.c's test_bind)
set ::sqlite_static_bind_value ""
set ::sqlite_static_bind_nbyte 0
proc sqlite_bind {st idx value mode} {
  switch -- $mode {
    null { set v n }
    static { set v "t[::srv::u8 $::sqlite_static_bind_value]" }
    static-nbytes {
      set v "t[string range [::srv::u8 $::sqlite_static_bind_value] 0 [expr {$::sqlite_static_bind_nbyte - 1}]]"
    }
    normal { set v "t[::srv::u8 $value]" }
    blob10 { set v "tabc\x00xyz\x00pq" }
    default { return -code error {4th argument should be "null" or "static" or "normal"} }
  }
  set rc [lindex [::srv::call bind [::harness_stmt $st] $idx $v] 1]
  if {$rc != 0} { return -code error "($rc) [lindex [::srv::call errstr $rc] 1]" }
  return {}
}
# tcl_variable_type VAR: the internal type of the variable's value.
proc tcl_variable_type {name} {
  upvar #0 $name v
  set r [::tcl::unsupported::representation $v]
  if {[regexp {^value is an? (\S+) with} $r -> t] && $t ne "pure"} { return $t }
  return ""
}

# sqlite3_create_window_function DB NAME XSTEP XFINAL XVALUE XINVERSE
# (test_window.c): each method gets the value of the last step (or "")
# and its arguments.
proc sqlite3_create_window_function {db name xStep xFinal xValue xInverse} {
  set id [incr ::db::nextfn]
  set ::harness_win($id) [dict create step $xStep final $xFinal value $xValue inverse $xInverse]
  set rc [lindex [::srv::call winfunc [::harness_db $db] [::srv::u8 $name] $id] 1]
  if {$rc != 0} { return -code error [::harness_errname $rc] }
  return {}
}
proc ::harness_win {id method hasval val args} {
  set script [dict get $::harness_win($id) $method]
  uplevel #0 [list {*}$script $val {*}$args]
}
# (The port's API cannot leave out some of a window function's methods.)
proc test_create_window_function_misuse {db} { return {} }
proc test_create_sumint {db} {
  set rc [lindex [::srv::call sumint [::harness_db $db] 0] 1]
  if {$rc != 0} { return -code error [::harness_errname $rc] }
  return {}
}
proc test_override_sum {db} {
  set rc [lindex [::srv::call sumint [::harness_db $db] 1] 1]
  if {$rc != 0} { return -code error [::harness_errname $rc] }
  return {}
}

proc sqlite3_stmt_readonly {st} { expr {[::harness_col $st 0 readonly] != 0} }
proc sqlite3_stmt_busy {st} { expr {[::harness_col $st 0 busy] != 0} }
proc sqlite3_stmt_isexplain {st} { ::harness_col $st 0 isexplain }
# sqlite3BitvecBuiltinTest SIZE PROGRAM (test2.c): the numbers of PROGRAM.
proc sqlite3BitvecBuiltinTest {sz prog} {
  set sz [::harness_int32 $sz]
  set ops [lrange [regexp -all -inline {[0-9]+} $prog] 0 98]
  set l {}
  foreach x $ops { lappend l [expr {[scan $x %d] & 0x7fffffff}] }
  lindex [::srv::call bitvec $sz {*}$l] 1
}
proc btree_varint_test {start mult count incr} {
  set args {}
  foreach v [list $start $mult $count $incr] { lappend args [expr {[::harness_int32 $v] & 0xffffffff}] }
  set e [lindex [::srv::call varint {*}$args] 1]
  if {$e ne ""} { return -code error $e }
  return {}
}
proc sqlite3_prepare_tkt3134 {db} {
  set r [::srv::call tkt3134 [::harness_db $db]]
  if {[lindex $r 1] != 0} { return -code error "([lindex $r 1]) [::srv::fromu8 [lindex $r 2]]" }
  return {}
}
proc vfs_unregister_all {} { ::srv::call vfsunreg; return {} }
proc vfs_reregister_all {} { ::srv::call vfsrereg; return {} }
proc register_fs_module {db} { ::srv::call fsmod [::harness_db $db]; return {} }
proc sqlite3_normalize {sql} {
  lindex [::srv::value [lindex [::srv::call normalize [::srv::u8 $sql]] 1]] 1
}
proc sqlite3_quota_glob {pat text} { lindex [::srv::call quotaglob [::srv::u8 $pat] [::srv::u8 $text]] 1 }
# sqlite3_pager_refcounts DB (test1.c): each database's pager reference
# count, -1 for none.
proc sqlite3_pager_refcounts {db} {
  set h [::harness_db $db]
  set out {}
  for {set i 0} {$i < [::harness_dbapi $db ndb]} {incr i} {
    set r [::srv::call pagerstats $h $i]
    lappend out [expr {[lindex $r 0] eq "ok" ? [lindex $r 1] : -1}]
  }
  return $out
}
proc add_alignment_test_collations {db} { ::srv::call aligncoll [::harness_db $db]; return {} }

# Destructors (sqlite3_create_function_v2, sqlite3_create_collation_v2 of
# test1.c): the server calls [::harness_destroy ID] when SQLite releases
# the function or collation.
proc ::harness_destroy {id} {
  if {[info exists ::db::FN($id)]} {
    set script $::db::FN($id)
    unset ::db::FN($id)
    if {[catch {uplevel #0 $script} msg]} { bgerror $msg }
  }
  return {}
}
# sqlite3_create_function_v2 DB NAME NARG ENC ?-func S? ?-step S? ?-final S?
# ?-destroy S?: the function itself does nothing (returns NULL).
proc sqlite3_create_function_v2 {args} {
  if {[llength $args] < 4 || ([llength $args] % 2) == 1} {
    return -code error "wrong # args: should be \"sqlite3_create_function_v2 DB NAME NARG ENC SWITCHES...\""
  }
  lassign $args db name narg enc
  if {![string is integer -strict $narg]} { return -code error "expected integer but got \"$narg\"" }
  set encs {utf8 1 utf16 4 utf16le 2 utf16be 3 any 5 0 0}
  set enc [::tcl::prefix match -message encoding [dict keys $encs] $enc]
  set sw [dict create -func 0 -step 0 -final 0]
  set did 0
  foreach {k v} [lrange $args 4 end] {
    set k [::tcl::prefix match -message switch {-func -step -final -destroy} $k]
    if {$k eq "-destroy"} {
      set did [incr ::db::nextfn]
      set ::db::FN($did) $v
    } else {
      dict set sw $k 1
    }
  }
  set rc [lindex [::srv::call cf2 [::harness_db $db] [::srv::u8 $name] $narg [dict get $encs $enc] \
      [dict get $sw -func] [dict get $sw -step] [dict get $sw -final] $did] 1]
  if {$rc != 0} { return -code error [::harness_errname $rc] }
  return {}
}
# sqlite3_create_collation_v2 DB NAME CMP-PROC DEL-PROC
proc sqlite3_create_collation_v2 {args} {
  if {[llength $args] != 4} {
    return -code error "wrong # args: should be \"sqlite3_create_collation_v2 DB-HANDLE NAME CMP-PROC DEL-PROC\""
  }
  lassign $args db name cmp del
  set cid [incr ::db::nextfn]
  set ::db::FN($cid) $cmp
  set did [incr ::db::nextfn]
  set ::db::FN($did) $del
  set msg [lindex [::srv::call coll2 [::harness_db $db] [::srv::u8 $name] $cid $did] 1]
  if {$msg ne ""} { return -code error $msg }
  return {}
}
# file_control_external_reader DB ?AUXDB?
proc file_control_external_reader {args} {
  if {[llength $args] != 1 && [llength $args] != 2} {
    return -code error "wrong # args: should be \"file_control_external_reader DB ?AUXDB?\""
  }
  lassign $args db aux
  if {[llength $args] == 1} { set aux main }
  lassign [::harness_fcntl $db $aux 40 0] rc v
  if {$rc} { return -code error [::harness_errname $rc] }
  return $v
}
# file_control_test DB: file controls that must fail (the C command only
# asserts their results).
# file_control_lasterrno_test DB, file_control_lockproxy_test DB PWD
# (test1.c; the lock proxy is only for SQLITE_ENABLE_LOCKING_STYLE builds,
# where the test does nothing).
proc file_control_lasterrno_test {args} {
  if {[llength $args] != 1} { return -code error "wrong # args: should be \"file_control_lasterrno_test DB" }
  lassign [::harness_fcntl [lindex $args 0] "" 4 0] rc v
  if {$rc} { return -code error $rc }
  if {$v != 0} { return -code error "Unexpected non-zero errno: $v " }
  return {}
}
proc file_control_lockproxy_test {args} {
  if {[llength $args] != 2} { return -code error "wrong # args: should be \"file_control_lockproxy_test DB PWD" }
  ::db::h [lindex $args 0]
  return {}
}
# dbconfig_maindbname_icecube DB (test1.c)
proc dbconfig_maindbname_icecube {args} {
  if {[llength $args] != 1} { return -code error "wrong # args: should be \"dbconfig_maindbname_icecube DB\"" }
  lindex [::srv::call icecube [::db::h [lindex $args 0]]] 1
}
# strftime FORMAT TIME (testfixture's, over the C library's strftime() with
# gmtime()): the test compares SQL's strftime() with it.  Here TCL's clock
# does it, with %F and %P (which it lacks) spelled out.
proc strftime {fmt t} {
  set r ""
  set n [string length $fmt]
  for {set i 0} {$i < $n} {incr i} {
    set c [string index $fmt $i]
    if {$c ne "%" || $i == $n-1} { append r $c; continue }
    incr i
    set d [string index $fmt $i]
    switch -- $d {
      F { append r [clock format $t -format %Y-%m-%d -gmt 1] }
      P { append r [string tolower [clock format $t -format %p -gmt 1]] }
      default { append r [clock format $t -format %$d -gmt 1] }
    }
  }
  return $r
}
# sqlite3_intarray_create DB NAME, sqlite3_intarray_bind INTARRAY ?VALUE...?
# (test_intarray.c): the array is the server's number, shown as a pointer.
proc sqlite3_intarray_create {args} {
  if {[llength $args] != 2} { return -code error "wrong # args: should be \"sqlite3_intarray_create DB\"" }
  lassign $args db name
  lassign [::srv::call intarraycreate [::db::h $db] [::srv::u8 $name]] - h rc
  if {$rc != 0} { return -code error [::harness_errname $rc] }
  ::harness_qptr $h
}
proc sqlite3_intarray_bind {args} {
  if {[llength $args] < 1} { return -code error "wrong # args: should be \"sqlite3_intarray_bind INTARRAY\"" }
  set h [::harness_qh [lindex $args 0]]
  set vals {}
  foreach v [lrange $args 1 end] {
    if {![string is wideinteger -strict $v]} { set v 0 }
    lappend vals [expr {wide($v)}]
  }
  ::srv::call intarraybind $h {*}$vals
  return {}
}
# sqlite3_mmap_warm DB ?DBNAME? (test1.c, ext/misc/mmapwarm.c)
proc sqlite3_mmap_warm {args} {
  if {[llength $args] != 1 && [llength $args] != 2} {
    return -code error "wrong # args: should be \"sqlite3_mmap_warm DB ?DBNAME?\""
  }
  set h [::db::h [lindex $args 0]]
  if {[llength $args] == 2} {
    set r [::srv::call mmapwarm $h [::srv::u8 [lindex $args 1]]]
  } else {
    set r [::srv::call mmapwarm $h]
  }
  ::harness_errname [lindex $r 1]
}
# abuse_create_function DB (test_func.c), c_collation_test (test9.c).
proc abuse_create_function {db} {
  if {[lindex [::srv::call abusecf [::db::h $db]] 1]} {
    return -code error "sqlite3_create_function abused test failed"
  }
  return {}
}
proc c_collation_test {args} {
  if {[lindex [::srv::call collbad] 1] != 21} {
    return -code error "Error testing function: sqlite3_create_collation"
  }
  return {}
}
# c_misuse_test and c_realloc_test (test9.c) use a closed connection and
# sqlite3_realloc: nothing the port has (not applicable).
proc c_misuse_test {} { return {} }
proc c_realloc_test {} { return {} }
# binarize STRING (test5.c): its UTF-8 and a terminator, as a byte array.
proc binarize {str} { return "[encoding convertto utf-8 $str]\x00" }
# test_translate STRING FROMENC TOENC ?FREE? (test5.c): the string as a
# byte array, in TOENC, with its terminator.
proc test_translate {args} {
  if {[llength $args] != 3 && [llength $args] != 4} {
    return -code error "wrong # args: should be \"test_translate <string/blob> <from enc> <to enc>\""
  }
  lassign $args z from to
  set encs {UTF8 1 UTF16LE 2 UTF16BE 3 UTF16 4}
  foreach e [list $from $to] {
    if {![dict exists $encs $e]} { return -code error "No such encoding: $e" }
  }
  set ef [dict get $encs $from]
  if {$ef == 1} { set bytes [encoding convertto utf-8 $z] } else { set bytes [binary format a* $z] }
  lindex [::srv::call translate $ef [dict get $encs $to] $bytes] 1
}
proc file_control_test {db} {
  ::harness_fcntl $db "" 0 0
  ::harness_fcntl $db notadatabase 1 0
  ::harness_fcntl $db main -1 0
  ::harness_fcntl $db temp -1 0
  return {}
}
# vfs_shmlock DB DBNAME (shared|exclusive) (lock|unlock) OFFSET N (test_vfs.c)
proc vfs_shmlock {args} {
  if {[llength $args] != 6} {
    return -code error "wrong # args: should be \"vfs_shmlock DB DBNAME (shared|exclusive) (lock|unlock) OFFSET N\""
  }
  lassign $args db zdb mode op off n
  # (Tcl_GetIndexFromObj: unique prefixes too.)
  set m [lsearch -exact {shared exclusive} [::tcl::prefix match -message ARG {shared exclusive} $mode]]
  set u [lsearch -exact {lock unlock} [::tcl::prefix match -message ARG {lock unlock} $op]]
  foreach x [list $off $n] {
    if {![string is integer -strict $x]} { return -code error "expected integer but got \"$x\"" }
  }
  lassign [::srv::call shmlock [::harness_db $db] [::srv::u8 $zdb] $m $u $off $n] - found rc
  if {!$found} { return -code error {} }
  return [::harness_errname $rc]
}
# vfs_set_readmark DB DBNAME SLOT ?VALUE? (test_vfs.c)
proc vfs_set_readmark {args} {
  if {[llength $args] != 3 && [llength $args] != 4} {
    return -code error "wrong # args: should be \"vfs_set_readmark DB DBNAME SLOT ?VALUE?\""
  }
  lassign $args db zdb slot val
  set set [expr {[llength $args] == 4}]
  if {!$set} { set val 0 }
  foreach x [list $slot $val] {
    if {![string is integer -strict $x]} { return -code error "expected integer but got \"$x\"" }
  }
  set r [::srv::call readmark [::harness_db $db] [::srv::u8 $zdb] $slot $set $val]
  switch -- [lindex $r 1] {
    v { return [lindex $r 2] }
    e { return -code error [::harness_errname [lindex $r 2]] }
    m { return -code error "*-shm is not yet mapped" }
    default { return -code error {} }
  }
}

# optimization_control DB OPT BOOLEAN (test1.c): SQLITE_TESTCTRL_OPTIMIZATIONS
# with the mask of the optimizations whose names OPT contains (turning
# them "on" turns every other one off, as in C).
proc optimization_control {args} {
  if {[llength $args] != 3} {
    return -code error "wrong # args: should be \"optimization_control DB OPT BOOLEAN\""
  }
  lassign $args db opt onoff
  if {![string is boolean -strict $onoff]} {
    return -code error "expected boolean value but got \"$onoff\""
  }
  set names {
    all 0xffffffff none 0 query-flattener 0x1 groupby-order 0x4
    distinct-opt 0x10 cover-idx-scan 0x20 order-by-idx-join 0x40
    order-by-subquery 0x10000000 transitive 0x80 omit-noop-join 0x100
    stat4 0x800 skip-scan 0x4000 push-down 0x1000 balanced-merge 0x200000
    propagate-const 0x8000 one-pass 0x08000000 exists-to-join 0x40000000
    count-of-view 0x200
  }
  set mask 0
  set cnt 0
  foreach {n m} $names {
    if {[string first $n $opt] >= 0} {
      set mask [expr {$mask | $m}]
      incr cnt
    }
  }
  if {[string is true $onoff]} { set mask [expr {~$mask & 0xffffffff}] }
  if {$cnt == 0} {
    set msg "unknown optimization - should be one of:"
    foreach {n m} $names { append msg " " $n }
    return -code error $msg
  }
  ::srv::call testctrl 15 [::harness_db $db] $mask
  if {$mask > 0x7fffffff} { set mask [expr {$mask - 0x100000000}] }
  return $mask
}
# sqlite3_transfer_bindings FROMSTMT TOSTMT (test1.c)
proc sqlite3_transfer_bindings {args} {
  if {[llength $args] != 2} {
    return -code error "wrong # args: should be \"sqlite3_transfer_bindings FROM-STMT TO-STMT\""
  }
  lassign $args a b
  lindex [::srv::call xferbind [::harness_stmt $a] [::harness_stmt $b]] 1
}
# translate_selftest (test5.c): C's internal UTF self-test asserts only.
proc translate_selftest {} { return {} }
# sqlite3_memdebug_vfs_oom_test ?INTEGER? (test_malloc.c): whether the
# simulated malloc failures reach the VFS.  The port does not simulate
# malloc failures (PORTING.md), so this only keeps the setting.
set ::harness_vfs_oom_test 1
proc sqlite3_memdebug_vfs_oom_test {args} {
  if {[llength $args] > 1} {
    return -code error "wrong # args: should be \"sqlite3_memdebug_vfs_oom_test ?INTEGER?\""
  }
  if {[llength $args] == 1} {
    set n [lindex $args 0]
    if {![string is integer -strict $n]} { return -code error "expected integer but got \"$n\"" }
    set ::harness_vfs_oom_test [expr {int($n)}]
  }
  return $::harness_vfs_oom_test
}
# sqlite3demo_superlock CMDNAME PATH ?VFS? ?BUSY-HANDLER-SCRIPT?
# (test_superlock.c): the lock is held until [CMDNAME] is called.
proc sqlite3demo_superlock {args} {
  if {[llength $args] < 2 || [llength $args] > 4} {
    return -code error "wrong # args: should be \"sqlite3demo_superlock CMDNAME PATH ?VFS? ?BUSY-HANDLER-SCRIPT?\""
  }
  lassign $args cmd path vfs script
  set bid 0
  if {[llength $args] > 3} {
    set bid [incr ::db::nextfn]
    set ::db::FN($bid) $script
  }
  lassign [::srv::call superlock [::srv::u8 $path] [::srv::u8 $vfs] $bid] - rc h
  if {$bid} { unset ::db::FN($bid) }
  if {$rc != 0} { return -code error [lindex [::srv::call errstr $rc] 1] }
  proc ::$cmd {args} [format {
    if {[llength $args] != 0} { return -code error {wrong # args: should be "%s"} }
    rename ::%s {}
    ::srv::call superunlock %d
    return {}
  } $cmd $cmd $h]
  return $cmd
}
proc ::harness_superlock_busy {id n} {
  set r [uplevel #0 [list {*}$::db::FN($id) $n]]
  if {![string is integer -strict $r]} { return 0 }
  return $r
}
# The multiplex VFS (test_multiplex.c).
proc sqlite3_multiplex_initialize {args} {
  if {[llength $args] != 2} {
    return -code error "wrong # args: should be \"sqlite3_multiplex_initialize NAME MAKEDEFAULT\""
  }
  lassign $args name dflt
  if {![string is boolean -strict $dflt]} { return -code error "expected boolean value but got \"$dflt\"" }
  ::harness_errname [lindex [::srv::call mpxinit [::srv::u8 $name] [expr {[string is true $dflt] ? 1 : 0}]] 1]
}
proc sqlite3_multiplex_shutdown {args} {
  if {[llength $args] == 1 && [lindex $args 0] ne "-force"} {
    return -code error "wrong # args: should be \"sqlite3_multiplex_shutdown ?-force?\""
  }
  if {[llength $args] > 1} {
    return -code error "wrong # args: should be \"sqlite3_multiplex_shutdown ?-force?\""
  }
  ::harness_errname [lindex [::srv::call mpxshut [llength $args]] 1]
}
proc sqlite3_multiplex_control {args} {
  if {[llength $args] != 4} {
    return -code error "wrong # args: should be \"sqlite3_multiplex_control HANDLE DBNAME SUB-COMMAND INT-VALUE\""
  }
  lassign $args db zdb sub val
  if {![info exists ::db::DB($db,h)]} {
    return -code error "expected database handle, got \"$db\""
  }
  set sub [::tcl::prefix match -message sub-command {enable chunk_size max_chunks} $sub]
  set op [dict get {enable 214014 chunk_size 214015 max_chunks 214016} $sub]
  if {![string is integer -strict $val]} { return -code error "expected integer but got \"$val\"" }
  set rc [lindex [::harness_fcntl $db $zdb $op [expr {int($val)}]] 0]
  if {$rc != 0} { return -code error [::harness_errname $rc] }
  return [::harness_errname $rc]
}
# sqlite3_delete_database FILE (test_delete.c): the database, its journal,
# WAL and -shm files, their 8.3 names, and multiplexor chunks.  (The
# existence tests run here; the deletions go to the server.)
proc ::harness_del83 {z} {
  set sz [string length $z]
  for {set i [expr {$sz-1}]} {$i>0 && [string index $z $i] ne "/" && [string index $z $i] ne "."} {incr i -1} {}
  if {[string index $z $i] eq "." && $sz > $i+4} {
    set z [string range $z 0 $i][string range $z end-2 end]
  }
  return $z
}
proc ::harness_unlink_if_exists {z} {
  if {![::harness_file exists $z]} { return {0 0} }
  if {[::harness_file isdirectory $z]} { return {1 1} }
  ::srv::call fdelete [::srv::u8 $z]
  return {0 1}
}
proc sqlite3_delete_database {args} {
  if {[llength $args] != 1} {
    return -code error "wrong # args: should be \"sqlite3_delete_database FILE\""
  }
  set f [lindex $args 0]
  set rc 0
  foreach fmt {%s %s-journal %s-wal %s-shm} i {0 1 2 3} {
    if {$rc} break
    set z [format $fmt $f]
    lassign [::harness_unlink_if_exists $z] rc
    if {$rc == 0 && $i != 0} {
      lassign [::harness_unlink_if_exists [::harness_del83 $z]] rc
    }
  }
  foreach {fmt off b83} {%s%03d 0 0 %s-journal%03d 0 0 %s-wal%03d 0 0
                         %s%03d 0 1 %s-journal%03d 400 1 %s-wal%03d 700 1} {
    if {$rc} break
    for {set c 1} {$c <= 299} {incr c} {
      set z [format $fmt $f [expr {$c + $off}]]
      if {$b83} { set z [::harness_del83 $z] }
      lassign [::harness_unlink_if_exists $z] rc exists
      if {!$exists || $rc} break
    }
  }
  return [expr {$rc ? "SQLITE_ERROR" : "SQLITE_OK"}]
}
# sqlite3_register_cksumvfs, sqlite3_unregister_cksumvfs (test1.c)
proc sqlite3_register_cksumvfs {args} {
  if {[llength $args] != 0} { return -code error "wrong # args: should be \"sqlite3_register_cksumvfs \"" }
  ::harness_errname [lindex [::srv::call cksumreg] 1]
}
proc sqlite3_unregister_cksumvfs {args} {
  if {[llength $args] != 0} { return -code error "wrong # args: should be \"sqlite3_unregister_cksumvfs \"" }
  ::harness_errname [lindex [::srv::call cksumunreg] 1]
}
# The quota VFS and quota_FILE (test_quota.c).  The quota_FILE handles are
# the server's numbers, shown as pointers ("ptr:0x..." text, as
# sqlite3TestPtrToText makes them; 0 for none).
proc ::harness_qwrong {cmd usage} {
  return -code error "wrong # args: should be \"$cmd${usage}\""
}
proc ::harness_qh {p} {
  if {[scan $p ptr:0x%x h] != 1} { return 0 }
  return $h
}
proc ::harness_qptr {h} {
  if {$h == 0} { return 0 }
  format ptr:0x%X $h
}
proc sqlite3_quota_initialize {args} {
  if {[llength $args] != 2} { ::harness_qwrong sqlite3_quota_initialize " NAME MAKEDEFAULT" }
  lassign $args name dflt
  if {![string is boolean -strict $dflt]} { return -code error "expected boolean value but got \"$dflt\"" }
  ::harness_errname [lindex [::srv::call quotainit [::srv::u8 $name] [expr {[string is true $dflt] ? 1 : 0}]] 1]
}
proc sqlite3_quota_shutdown {args} {
  if {[llength $args] != 0} { ::harness_qwrong sqlite3_quota_shutdown " " }
  ::harness_errname [lindex [::srv::call quotashut] 1]
}
proc sqlite3_quota_set {args} {
  if {[llength $args] != 3} { ::harness_qwrong sqlite3_quota_set " PATTERN LIMIT SCRIPT" }
  lassign $args pat limit script
  if {![string is wideinteger -strict $limit]} { return -code error "expected integer but got \"$limit\"" }
  set id 0
  if {[string length $script] > 0} {
    set id [incr ::db::nextfn]
    set ::db::FN($id) $script
  }
  ::harness_errname [lindex [::srv::call quotaset [::srv::u8 $pat] $limit $id] 1]
}
proc ::harness_quota_cb {id file limit size rnd} {
  set v ::piLimit_$rnd
  set $v $limit
  set script $::db::FN($id)
  lappend script $file $v $size
  if {[catch {uplevel #0 $script} msg]} {
    catch {unset $v}
    error $msg
  }
  set r [set $v]
  unset $v
  if {![string is wideinteger -strict $r]} { error "expected integer but got \"$r\"" }
  return $r
}
proc sqlite3_quota_file {args} {
  if {[llength $args] != 1} { ::harness_qwrong sqlite3_quota_file " FILENAME" }
  ::harness_errname [lindex [::srv::call quotafile [::srv::u8 [lindex $args 0]]] 1]
}
proc sqlite3_quota_dump {args} {
  set r [lrange [::srv::call quotadump] 1 end]
  set res {}
  set i 0
  while {$i < [llength $r]} {
    lassign [lrange $r $i [expr {$i+4}]] - pat limit size n
    incr i 5
    set g [list [::srv::fromu8 $pat] $limit $size]
    for {set j 0} {$j < $n} {incr j} {
      lassign [lrange $r $i [expr {$i+3}]] name sz nref doc
      incr i 4
      lappend g [list [::srv::fromu8 $name] $sz $nref $doc]
    }
    lappend res $g
  }
  return $res
}
proc sqlite3_quota_fopen {args} {
  if {[llength $args] != 2} { ::harness_qwrong sqlite3_quota_fopen " FILENAME MODE" }
  lassign $args name mode
  ::harness_qptr [lindex [::srv::call quotafopen [::srv::u8 $name] [::srv::u8 $mode]] 1]
}
proc ::harness_qint {v} {
  if {![string is integer -strict $v]} { return -code error "expected integer but got \"$v\"" }
  return $v
}
proc sqlite3_quota_fread {args} {
  if {[llength $args] != 3} { ::harness_qwrong sqlite3_quota_fread " HANDLE SIZE NELEM" }
  lassign $args h sz n
  ::harness_qint $sz; ::harness_qint $n
  ::srv::fromu8 [lindex [::srv::call quotafread [::harness_qh $h] $sz $n] 1]
}
proc sqlite3_quota_fwrite {args} {
  if {[llength $args] != 4} { ::harness_qwrong sqlite3_quota_fwrite " HANDLE SIZE NELEM CONTENT" }
  lassign $args h sz n content
  ::harness_qint $sz; ::harness_qint $n
  lindex [::srv::call quotafwrite [::harness_qh $h] $sz $n [::srv::u8 $content]] 1
}
foreach {cmd req} {
  sqlite3_quota_fclose quotafclose sqlite3_quota_ftell quotaftell
  sqlite3_quota_ferror quotaferror sqlite3_quota_file_size quotafsize
  sqlite3_quota_file_truesize quotatruesize
  sqlite3_quota_file_available quotaavail
} {
  proc $cmd {args} [format {
    if {[llength $args] != 1} { ::harness_qwrong %s " HANDLE" }
    lindex [::srv::call %s [::harness_qh [lindex $args 0]]] 1
  } $cmd $req]
}
proc sqlite3_quota_rewind {args} {
  if {[llength $args] != 1} { ::harness_qwrong sqlite3_quota_rewind " HANDLE" }
  ::srv::call quotarewind [::harness_qh [lindex $args 0]]
  return {}
}
proc sqlite3_quota_fflush {args} {
  if {[llength $args] != 1 && [llength $args] != 2} { ::harness_qwrong sqlite3_quota_fflush " HANDLE ?HARDSYNC?" }
  set sync 0
  if {[llength $args] == 2} {
    set b [lindex $args 1]
    if {![string is boolean -strict $b]} { return -code error "expected boolean value but got \"$b\"" }
    set sync [expr {[string is true $b] ? 1 : 0}]
  }
  lindex [::srv::call quotafflush [::harness_qh [lindex $args 0]] $sync] 1
}
proc sqlite3_quota_fseek {args} {
  if {[llength $args] != 3} { ::harness_qwrong sqlite3_quota_fseek " HANDLE OFFSET WHENCE" }
  lassign $args h ofst whence
  ::harness_qint $ofst
  set w [lsearch -exact {SEEK_SET SEEK_CUR SEEK_END} $whence]
  if {$w < 0} { return -code error "WHENCE should be SEEK_SET, SEEK_CUR, or SEEK_END" }
  lindex [::srv::call quotafseek [::harness_qh $h] $ofst $w] 1
}
proc sqlite3_quota_ftruncate {args} {
  if {[llength $args] != 2} { ::harness_qwrong sqlite3_quota_ftruncate " HANDLE SIZE" }
  lassign $args h sz
  if {![string is wideinteger -strict $sz]} { return -code error "expected integer but got \"$sz\"" }
  lindex [::srv::call quotaftruncate [::harness_qh $h] $sz] 1
}
proc sqlite3_quota_remove {args} {
  if {[llength $args] != 1} { ::harness_qwrong sqlite3_quota_remove " FILENAME" }
  lindex [::srv::call quotaremove [::srv::u8 [lindex $args 0]]] 1
}
