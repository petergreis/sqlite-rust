# The FTS5 test commands of testfixture (ext/fts5/fts5_tcl.c), on the
# server (tools/tcltest/fts5.c, crates/tcltest/src/fts5.rs).

namespace eval ::f5t {
  # FN(id): script of an auxiliary function or tokenizer module.
  variable next 0
  # The scripts of the running xTokenize and xQueryPhrase calls.
  variable cbstack {}
}

proc ::f5t::db {x} {
  set h [::harness_db $x]
  if {$h == 0} { error "" }
  return $h
}

# The result of an auxiliary function, typed as xF5tFunction does (by the
# TCL value's internal representation).
proc ::f5t::result {v} {
  set r [tcl::unsupported::representation $v]
  regexp {^value is a (\S+)} $r -> t
  if {$t eq "bytearray" && [string match "*no string representation*" $r]} {
    return "b$v"
  }
  switch -- $t {
    boolean - booleanString {
      if {[string is integer -strict $v]} { return "i[expr {wide($v)}]" }
      return "i[expr {$v ? 1 : 0}]"
    }
    double { return [::srv::encode real $v] }
    int - wideInt { return "i[expr {wide($v)}]" }
  }
  return "t[::srv::u8 $v]"
}

# "f5tcall ID HANDLE VALUE...": run the function's script.
proc ::srv::callback_f5tcall {r} {
  lassign $r - id hdl
  set cmd $::f5t::FN($id)
  lappend cmd $hdl
  foreach a [lrange $r 3 end] {
    lassign [value $a] t v
    lappend cmd $v
  }
  interp alias {} ::$hdl {} ::f5t::api $hdl
  set rc [catch {uplevel #0 $cmd} res]
  rename ::$hdl {}
  if {$rc} {
    send [list reterr [u8 $res]]
  } else {
    send [list ret [::f5t::result $res]]
  }
}

# f5tResultToErrorCode: the script's result as "SQLITE_..." (an error is
# SQLITE_ERROR).
proc ::f5t::cbresult {rc res} {
  if {$rc} { return "tSQLITE_ERROR" }
  return "t[::srv::u8 $res]"
}

# "f5tcb TOKEN START END": the script of xTokenize.
proc ::srv::callback_f5tcb {r} {
  lassign $r - tok a b
  lassign [lindex $::f5t::cbstack end] level cmd
  lappend cmd [fromu8 $tok] $a $b
  set rc [catch {uplevel #$level $cmd} res]
  set ::f5t::lastres $res
  send [list ret [::f5t::cbresult $rc $res]]
}

# "f5tqp HANDLE": the script of xQueryPhrase.
proc ::srv::callback_f5tqp {r} {
  set hdl [lindex $r 1]
  lassign [lindex $::f5t::cbstack end] level cmd
  lappend cmd $hdl
  interp alias {} ::$hdl {} ::f5t::api $hdl
  set rc [catch {uplevel #$level $cmd} res]
  rename ::$hdl {}
  set ::f5t::lastres $res
  send [list ret [::f5t::cbresult $rc $res]]
}

# "f5ttok create ID ARG..." and "f5ttok tok SCRIPT FLAGS TEXT".
proc ::srv::callback_f5ttok {r} {
  set op [lindex $r 1]
  if {$op eq "create"} {
    set cmd $::f5t::FN([lindex $r 2])
    foreach a [lrange $r 3 end] { lappend cmd [fromu8 $a] }
  } else {
    set cmd [fromu8 [lindex $r 2]]
    lappend cmd [lindex $r 3] [fromu8 [lindex $r 4]]
  }
  if {[catch {uplevel #0 $cmd} res]} {
    send [list reterr [u8 $res]]
  } else {
    send [list ret "t[u8 $res]"]
  }
}

# The command of an API handle (xF5tApi).
proc ::f5t::api {hdl args} {
  set subs {
    xColumnCount 0 {} xRowCount 0 {} xColumnTotalSize 1 COL
    xTokenize 2 {TEXT SCRIPT} xPhraseCount 0 {} xPhraseSize 1 PHRASE
    xInstCount 0 {} xInst 1 IDX xRowid 0 {} xColumnText 1 COL
    xColumnSize 1 COL xQueryPhrase 2 {PHRASE SCRIPT} xSetAuxdata 1 VALUE
    xGetAuxdata 1 CLEAR xSetAuxdataInt 1 INTEGER xGetAuxdataInt 1 CLEAR
    xPhraseForeach 4 {IPHRASE COLVAR OFFVAR SCRIPT}
    xPhraseColumnForeach 3 {IPHRASE COLVAR SCRIPT}
    xQueryToken 2 {IPHRASE ITERM} xInstToken 2 {IDX ITERM} xColumnLocale 1 COL
  }
  if {[llength $args] < 1} {
    error "wrong # args: should be \"$hdl SUB-COMMAND\""
  }
  set sub [lindex $args 0]
  set names {}
  foreach {n k m} $subs { lappend names $n }
  if {[lsearch -exact $names $sub] < 0} {
    set m [lsearch -all -inline -glob $names $sub*]
    if {[llength $m] == 1} {
      set sub [lindex $m 0]
    } else {
      error "bad SUB-COMMAND \"$sub\": must be [join [lrange $names 0 end-1] {, }], or [lindex $names end]"
    }
  }
  set i [lsearch -exact $names $sub]
  lassign [lrange $subs [expr {$i*3}] [expr {$i*3+2}]] n k msg
  if {[llength $args] - 1 != $k} {
    error "wrong # args: should be \"$hdl $msg\""
  }
  set a [lrange $args 1 end]
  set ints {xColumnTotalSize xPhraseSize xInst xColumnText xColumnSize
            xQueryPhrase xSetAuxdataInt xQueryToken xInstToken xColumnLocale
            xPhraseForeach xPhraseColumnForeach}
  if {[lsearch -exact $ints $sub] >= 0} {
    set x [lindex $a 0]
    if {![string is integer -strict $x]} {
      error "expected integer but got \"$x\""
    }
  }
  if {$sub eq "xQueryToken" || $sub eq "xInstToken"} {
    foreach x $a {
      if {![string is integer -strict $x]} { error "expected integer but got \"$x\"" }
    }
  }
  if {$sub eq "xGetAuxdata" || $sub eq "xGetAuxdataInt"} {
    set x [lindex $a 0]
    if {![string is boolean -strict $x]} {
      error "expected boolean value but got \"$x\""
    }
    set a [list [expr {$x ? 1 : 0}]]
  }
  switch -- $sub {
    xTokenize - xQueryPhrase {
      lassign $a x script
      if {$sub eq "xTokenize"} { set x [::srv::u8 $x] }
      # (The script runs in the caller's frame, as Tcl_EvalObjEx does.)
      lappend ::f5t::cbstack [list [expr {[info level] - 1}] $script]
      set r [::srv::call f5tapi $hdl $sub $x]
      set ::f5t::cbstack [lrange $::f5t::cbstack 0 end-1]
      if {[lindex $r 0] eq "err"} { error [::harness_errname [lindex $r 1]] }
      set rc [lindex $r 1]
      if {$rc == 0} { return }
      if {$sub eq "xQueryPhrase"} { error [::harness_errname $rc] }
      return -code $rc [expr {[info exists ::f5t::lastres] ? $::f5t::lastres : ""}]
    }
    xPhraseForeach - xPhraseColumnForeach {
      if {$sub eq "xPhraseForeach"} {
        lassign $a iphrase colvar offvar script
        set r [::srv::call f5tapi $hdl phraselist $iphrase]
        set step 2
      } else {
        lassign $a iphrase colvar script
        set r [::srv::call f5tapi $hdl phrasecols $iphrase]
        set step 1
      }
      if {[lindex $r 0] eq "err"} { error [::harness_errname [lindex $r 1]] }
      set l [lrange $r 1 end]
      for {set j 0} {$j < [llength $l]} {incr j $step} {
        uplevel 1 [list set $colvar [lindex $l $j]]
        if {$step == 2} { uplevel 1 [list set $offvar [lindex $l [expr {$j+1}]]] }
        set rc [catch {uplevel 1 $script} res]
        if {$rc == 3} break
        if {$rc == 4} continue
        if {$rc} { return -code $rc $res }
      }
      return
    }
    xSetAuxdata {
      set r [::srv::call f5tapi $hdl $sub [::srv::u8 [lindex $a 0]]]
    }
    default {
      set r [::srv::call f5tapi $hdl $sub {*}$a]
    }
  }
  if {[lindex $r 0] eq "err"} {
    set e [lindex $r 1]
    if {[string is integer -strict $e]} { set e [::harness_errname $e] }
    error $e
  }
  switch -- $sub {
    xInst { return [lrange $r 1 3] }
    xColumnText - xQueryToken - xInstToken - xColumnLocale - xGetAuxdata {
      return [::srv::fromu8 [lindex $r 1]]
    }
    xSetAuxdata - xSetAuxdataInt { return }
  }
  return [lindex $r 1]
}

proc sqlite3_fts5_create_function {args} {
  if {[llength $args] != 3} {
    error {wrong # args: should be "sqlite3_fts5_create_function DB NAME SCRIPT"}
  }
  lassign $args db name script
  set id [incr ::f5t::next]
  set ::f5t::FN($id) $script
  set r [::srv::call f5tfunc [::f5t::db $db] [::srv::u8 $name] $id]
  if {[lindex $r 0] eq "err"} { error [::srv::fromu8 [lindex $r 1]] }
  if {[lindex $r 1] != 0} { error "error: [::srv::fromu8 [lindex $r 2]]" }
  return
}

proc sqlite3_fts5_create_tokenizer {args} {
  if {[llength $args] < 3} {
    error {wrong # args: should be "sqlite3_fts5_create_tokenizer ?OPTIONS? DB NAME SCRIPT"}
  }
  set v2 0; set version 2; set parent {}
  set opts [lrange $args 0 end-3]
  for {set i 0} {$i < [llength $opts]} {incr i} {
    set o [lindex $opts $i]
    set m [lsearch -all -inline -glob {-v2 -parent -version} $o*]
    if {[llength $m] != 1 && [lsearch -exact {-v2 -parent -version} $o] < 0} {
      error "bad OPTION \"$o\": must be -v2, -parent, or -version"
    }
    if {[lsearch -exact {-v2 -parent -version} $o] >= 0} { set m $o }
    switch -- $m {
      -v2 { set v2 1 }
      -parent {
        incr i
        if {$i == [llength $opts]} { error "option requires an argument: -parent" }
        set parent [lindex $opts $i]
      }
      -version {
        incr i
        if {$i == [llength $opts]} { error "option requires an argument: -version" }
        set version [lindex $opts $i]
        if {![string is integer -strict $version]} { error "expected integer but got \"$version\"" }
      }
    }
  }
  lassign [lrange $args end-2 end] db name script
  set id [incr ::f5t::next]
  set ::f5t::FN($id) $script
  set r [::srv::call f5tcreatetok [::f5t::db $db] [::srv::u8 $name] $id $v2 $version [::srv::u8 $parent]]
  if {[lindex $r 0] eq "err"} { error [::srv::fromu8 [lindex $r 1]] }
  if {[lindex $r 1] != 0} {
    if {$v2} { error "error in fts5_api.xCreateTokenizer_v2()" }
    error "error in fts5_api.xCreateTokenizer()"
  }
  return
}

proc sqlite3_fts5_token {args} {
  set col 0
  if {[llength $args] == 4} {
    set o [lindex $args 0]
    set n [string length $o]
    if {$n >= 2 && $n <= 10 && [string equal -length $n $o "-colocated"]} {
      set col 1
    } else {
      error {wrong # args: should be "sqlite3_fts5_token ?-colocated? TEXT START END"}
    }
  } elseif {[llength $args] != 3} {
    error {wrong # args: should be "sqlite3_fts5_token ?-colocated? TEXT START END"}
  }
  lassign [lrange $args end-2 end] tok a b
  foreach x [list $a $b] {
    if {![string is integer -strict $x]} { error "expected integer but got \"$x\"" }
  }
  set r [::srv::call f5ttoken $col [::srv::u8 $tok] $a $b]
  if {[lindex $r 0] eq "err"} { error [lindex $r 1] }
  set rc [lindex $r 1]
  if {$rc != 0} { error [::harness_errname $rc] }
  return SQLITE_OK
}

proc sqlite3_fts5_locale {args} {
  if {[llength $args] != 0} { error {wrong # args: should be "sqlite3_fts5_locale "} }
  set r [::srv::call f5tlocale]
  if {[lindex $r 0] eq "err"} { error [lindex $r 1] }
  return [::srv::fromu8 [lindex $r 1]]
}

proc sqlite3_fts5_tokenize {args} {
  if {[llength $args] != 3 && [llength $args] != 4} {
    error {wrong # args: should be "sqlite3_fts5_tokenize ?-subst? DB NAME TEXT"}
  }
  set subst 0
  if {[llength $args] == 4} {
    if {[lindex $args 0] ne "-subst"} { error "unrecognized option: [lindex $args 0]" }
    set subst 1
  }
  lassign [lrange $args end-2 end] db name text
  set l {}
  foreach x $name { lappend l [::srv::u8 $x] }
  set r [::srv::call f5ttokenize $subst [::f5t::db $db] {*}$l [::srv::u8 $text]]
  if {[lindex $r 0] eq "err"} { error [::srv::fromu8 [lindex $r 1]] }
  set out {}
  foreach x [lrange $r 1 end] { lappend out [::srv::fromu8 $x] }
  return $out
}

# The library is not built with SQLITE_DEBUG: the command does nothing.
proc sqlite3_fts5_may_be_corrupt {args} { return }

# f5t_fts5HashKey (p[i] is a signed char).
proc sqlite3_fts5_token_hash {args} {
  if {[llength $args] != 2} { error {wrong # args: should be "sqlite3_fts5_token_hash NSLOT TOKEN"} }
  lassign $args nslot tok
  binary scan [::srv::u8 $tok] c* bytes
  set h 13
  for {set i [expr {[llength $bytes]-1}]} {$i >= 0} {incr i -1} {
    set h [expr {(($h << 3) ^ $h ^ [lindex $bytes $i]) & 0xffffffff}]
  }
  return [expr {$h % $nslot}]
}

proc ::f5t::reg {what db args} {
  set r [::srv::call f5treg $what [::f5t::db $db] {*}$args]
  if {[lindex $r 0] eq "err"} { error [::srv::fromu8 [lindex $r 1]] }
  set rc [lindex $r 1]
  if {$rc != 0} {
    if {$what in {origintext dropcorrupt}} { error "error: [::srv::fromu8 [lindex $r 2]]" }
    error [::harness_errname $rc]
  }
  return
}
proc sqlite3_fts5_register_matchinfo {db} { ::f5t::reg matchinfo $db }
proc sqlite3_fts5_register_fts5tokenize {db} { ::f5t::reg fts5tokenize $db }
proc sqlite3_fts5_register_origintext {db} { ::f5t::reg origintext $db }
proc sqlite3_fts5_register_str {db} { ::f5t::reg str $db }
proc sqlite3_fts5_drop_corrupt_table {db zdb tab} {
  ::f5t::reg dropcorrupt $db [::srv::u8 $zdb] [::srv::u8 $tab]
}
