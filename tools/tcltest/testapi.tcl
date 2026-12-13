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
  ::srv::call devsym $dc $ss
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
proc sqlite3_shutdown {} { ::harness_errname [lindex [::srv::call shutdown] 1] }
proc sqlite3_initialize {} { ::harness_errname [lindex [::srv::call initialize] 1] }
proc sqlite3_config_uri {b} {
  ::harness_errname [lindex [::srv::call config uri [expr {$b ? 1 : 0}]] 1]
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
