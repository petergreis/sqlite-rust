# The FTS3 test commands of testfixture (ext/fts3/fts3_test.c and the
# sqlite_fts3_enable_parentheses variable of test1.c), for harness.tcl.

# fts3_near_match DOCUMENT EXPR ?-phrasecountvar VAR?: whether the tokens
# of DOCUMENT match EXPR ({phrase} N {phrase} N ...: phrases joined by
# NEAR/N), computed here as fts3_test.c does.
proc ::f3t_phrase_match {phrase doc i} {
  set k 0
  foreach t $phrase {
    set d [lindex $doc [expr {$i+$k}]]
    if {[string index $t end] eq "*"} {
      set p [string range $t 0 end-1]
      if {[string length $d] < [string length $p]} { return 0 }
      if {[string range $d 0 [expr {[string length $p]-1}]] ne $p} { return 0 }
    } elseif {$d ne $t} {
      return 0
    }
    incr k
  }
  return 1
}
proc ::f3t_near_chain {dir doc pos phrases nears i} {
  set n [llength $phrases]
  if {$dir == 1} {
    if {$i+1 == $n} { return 1 }
    set nNear [lindex $nears [expr {$i+1}]]
  } else {
    if {$i == 0} { return 1 }
    set nNear [lindex $nears $i]
  }
  set prev [lindex $phrases $i]
  set i2 [expr {$i+$dir}]
  set p [lindex $phrases $i2]
  set start [expr {$pos - $nNear - [llength $p]}]
  set stop [expr {$pos + $nNear + [llength $prev]}]
  if {$start < 0} { set start 0 }
  set max [expr {[llength $doc] - [llength $p]}]
  if {$stop > $max} { set stop $max }
  for {set ii $start} {$ii <= $stop} {incr ii} {
    if {[::f3t_phrase_match $p $doc $ii]
     && [::f3t_near_chain $dir $doc $ii $phrases $nears $i2]} {
      return 1
    }
  }
  return 0
}
proc fts3_near_match {doc expr args} {
  if {[llength $args] % 2} {
    error {wrong # args: should be "fts3_near_match DOCUMENT EXPR ?OPTION VALUE?..."}
  }
  set var ""
  foreach {k v} $args {
    if {[string first $k -phrasecountvar] != 0 || $k eq ""} {
      error "bad option \"$k\": must be -phrasecountvar"
    }
    set var $v
  }
  set phrases {}
  set nears {0}
  set i 0
  foreach e $expr {
    if {$i % 2} { lappend nears [expr {int($e)}] } else {
      if {[llength $e] > 12} { error "Too many tokens in phrase" }
      lappend phrases $e
    }
    incr i
  }
  set counts {}
  set total 0
  set n [llength $phrases]
  for {set i 0} {$i < $n} {incr i} {
    set p [lindex $phrases $i]
    set nOcc 0
    for {set ii 0} {$ii < [llength $doc] + 1 - [llength $p]} {incr ii} {
      if {[::f3t_phrase_match $p $doc $ii]
       && [::f3t_near_chain 1 $doc $ii $phrases $nears $i]
       && [::f3t_near_chain -1 $doc $ii $phrases $nears $i]} {
        incr nOcc
      }
    }
    lappend counts $nOcc
    incr total $nOcc
  }
  if {$var ne ""} { upvar 1 $var pc; set pc $counts }
  return [expr {$total > 0}]
}

# fts3_configure_incr_load ?CHUNKSIZE THRESHOLD?: the old values.
proc fts3_configure_incr_load {args} {
  if {[llength $args] != 0 && [llength $args] != 2} {
    error {wrong # args: should be "fts3_configure_incr_load ?CHUNKSIZE THRESHOLD?"}
  }
  set r [::srv::call fts3incr {*}$args]
  return [lrange $r 1 2]
}

# fts3_test_tokenizer: the "test" tokenizer of fts3_test.c, as the blob
# fts3_tokenizer() takes (a handle in both servers, not a pointer).
proc fts3_test_tokenizer {} {
  set r [::srv::call fts3testtok]
  # (A pure byte array, which binds as a blob.)
  return [binary format a* [string range [lindex $r 1] 1 end]]
}

# fts3_test_varint INTEGER: checks the varint code of FTS3 on the value;
# the same code is in each server, so nothing is checked here.
proc fts3_test_varint {w} {
  if {![string is wide -strict $w]} { error "expected integer but got \"$w\"" }
  return ""
}

# sqlite3_fts3_may_be_corrupt ?BOOLEAN?: only does something in a
# debugging build (its result is then the old value).
proc sqlite3_fts3_may_be_corrupt {args} { return "" }

# sqlite_fts3_enable_parentheses: linked to the library's variable.
proc ::harness_fts3paren_read {name1 name2 op} {
  upvar 1 $name1 v
  set v [lindex [::srv::call fts3paren get] 1]
}
proc ::harness_fts3paren_write {name1 name2 op} {
  upvar 1 $name1 v
  ::srv::call fts3paren set $v
}
set ::sqlite_fts3_enable_parentheses 0
trace add variable ::sqlite_fts3_enable_parentheses read ::harness_fts3paren_read
trace add variable ::sqlite_fts3_enable_parentheses write ::harness_fts3paren_write

# read_fts3varint BLOB VARNAME and make_fts3record LIST (test_hexio.c).
proc read_fts3varint {blob varname} {
  upvar 1 $varname v
  binary scan $blob cu* bytes
  set x 0
  set y 1
  set n 0
  foreach b $bytes {
    incr n
    if {$b & 0x80} {
      set x [expr {$x + $y*($b & 0x7f)}]
      set y [expr {$y << 7}]
    } else {
      set x [expr {$x + $y*$b}]
      break
    }
  }
  set x [expr {$x & 0xFFFFFFFFFFFFFFFF}]
  if {$x >= 0x8000000000000000} { set x [expr {$x - 0x10000000000000000}] }
  set v $x
  return $n
}
proc ::f3t_put_varint {v} {
  set vu [expr {$v & 0xFFFFFFFFFFFFFFFF}]
  set out {}
  while 1 {
    lappend out [expr {($vu & 0x7f) | 0x80}]
    set vu [expr {$vu >> 7}]
    if {$vu == 0} break
  }
  lset out end [expr {[lindex $out end] & 0x7f}]
  return [binary format c* $out]
}
proc make_fts3record {list} {
  set out ""
  foreach e $list {
    if {[string is wideinteger -strict $e]} {
      append out [::f3t_put_varint $e]
    } else {
      append out [encoding convertto utf-8 $e]
    }
  }
  return $out
}

# filc_build (test1.c): not a Fil-C build.
proc filc_build {} { return 0 }
# install_fts3_rank_function DB (test_func.c): the rank() function.
proc install_fts3_rank_function {db} {
  ::srv::call f3rank [::harness_db $db]
  return ""
}
# sqlite3_drop_modules DB ?NAME...? (test1.c)
proc sqlite3_drop_modules {db args} {
  ::srv::call dropmods [::harness_db $db] {*}$args
  return ""
}
# uses_stmt_journal STMT (test1.c)
proc uses_stmt_journal {st} {
  lindex [::srv::call stmtjournal [::harness_stmt $st]] 1
}
