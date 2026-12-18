// Generated from test/printf.test by tools/tcl2rust/printf_test.py.  Do not edit.
//
// 1181 tests converted.  Not converted:
//   printf-1.17.4: regular expression too complex for the test helper
//   printf-3.1: expected value uses variables or commands
//   printf-3.2: expected value uses variables or commands
//   printf-3.3: expected value uses variables or commands
//   printf-3.4: expected value uses variables or commands
//   printf-3.5: expected value uses variables or commands
//   printf-3.6: expected value uses variables or commands
//   printf-3.7: expected value uses variables or commands
//   printf-5.1: body has several commands
//   printf-9.5: expected value uses variables or commands
//   printf-14.2: uses sqlite3_mprintf_n_test
//   line 3742: `for` loop (ported by hand where possible)
//   line 3761: `foreach` loop (ported by hand where possible)
//   line 3767: `foreach` loop (ported by hand where possible)
//   printf-16.1: do_execsql_test (needs the SQL engine)
//   printf-17.1: do_execsql_test (needs the SQL engine)
//   printf-17.2: do_execsql_test (needs the SQL engine)
//   printf-17.3: do_execsql_test (needs the SQL engine)
//   printf-17.4: do_execsql_test (needs the SQL engine)
//   printf-17.5: do_execsql_test (needs the SQL engine)
//   printf-17.6: do_execsql_test (needs the SQL engine)
//   printf-17.7: do_execsql_test (needs the SQL engine)
//   printf-17.8: do_execsql_test (needs the SQL engine)
//   printf-17.9: do_execsql_test (needs the SQL engine)
//   printf-17.10: do_execsql_test (needs the SQL engine)
//   printf-17.11: do_execsql_test (needs the SQL engine)
//   printf-17.12: do_execsql_test (needs the SQL engine)
//   printf-18.1: do_execsql_test (needs the SQL engine)
//   printf-19.1: do_execsql_test (needs the SQL engine)
//   printf-19.2: do_execsql_test (needs the SQL engine)
//   printf-19.3: do_execsql_test (needs the SQL engine)
//   printf-20.1: do_execsql_test (needs the SQL engine)
//   printf-20.2: do_execsql_test (needs the SQL engine)
//   printf-20.3: do_execsql_test (needs the SQL engine)
//   printf-20.4: do_execsql_test (needs the SQL engine)
//   printf-20.5: do_execsql_test (needs the SQL engine)
//   printf-20.6: do_execsql_test (needs the SQL engine)
//   printf-20.7: do_execsql_test (needs the SQL engine)
//   printf-20.8: do_execsql_test (needs the SQL engine)
//   printf-20.9: do_execsql_test (needs the SQL engine)
//   printf-20.10: do_execsql_test (needs the SQL engine)
//   printf-20.11: do_execsql_test (needs the SQL engine)
//   printf-20.12: do_execsql_test (needs the SQL engine)
//   printf-20.13: do_execsql_test (needs the SQL engine)
//   printf-20.14: do_execsql_test (needs the SQL engine)
//   printf-20.15: do_execsql_test (needs the SQL engine)
//   printf-20.16: do_execsql_test (needs the SQL engine)
//   printf-20.17: do_execsql_test (needs the SQL engine)
//   printf-20.18: do_execsql_test (needs the SQL engine)
//   printf-20.19: do_execsql_test (needs the SQL engine)
//   printf-20.20: do_execsql_test (needs the SQL engine)
//   printf-20.21: do_execsql_test (needs the SQL engine)
//   printf-20.22: do_execsql_test (needs the SQL engine)
//   printf-20.23: do_execsql_test (needs the SQL engine)
//   printf-20.24: do_execsql_test (needs the SQL engine)
//   printf-20.25: do_execsql_test (needs the SQL engine)
//   printf-20.26: do_execsql_test (needs the SQL engine)
//   printf-20.27: do_execsql_test (needs the SQL engine)

use super::{Call, Case, Expect};

pub const CASES: &[Case] = &[
    Case {
        name: "printf-1.1.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [1, 1, 1]),
        expect: Expect::Exact("abc: 1 1 1 :xyz"),
    },
    Case {
        name: "printf-1.1.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [1, 1, 1]),
        expect: Expect::Exact("abc: (     1) (     1) (     1) :xyz"),
    },
    Case {
        name: "printf-1.1.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [1, 1, 1]),
        expect: Expect::Exact("abc: (1     ) (1     ) (1     ) :xyz"),
    },
    Case {
        name: "printf-1.1.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [1, 1, 1]),
        expect: Expect::Exact("abc: (    +1) (     1) (     1) :xyz"),
    },
    Case {
        name: "printf-1.1.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [1, 1, 1]),
        expect: Expect::Exact("abc: (000001) (000001) (000001) :xyz"),
    },
    Case {
        name: "printf-1.1.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [1, 1, 1]),
        expect: Expect::Exact("abc: (     1) (     1) (     1) :xyz"),
    },
    Case {
        name: "printf-1.1.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [1, 1, 1]),
        expect: Expect::Exact("abc: (     1) (   0x1) (    01) :xyz"),
    },
    Case {
        name: "printf-1.2.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [2, 2, 2]),
        expect: Expect::Exact("abc: 2 2 2 :xyz"),
    },
    Case {
        name: "printf-1.2.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [2, 2, 2]),
        expect: Expect::Exact("abc: (     2) (     2) (     2) :xyz"),
    },
    Case {
        name: "printf-1.2.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [2, 2, 2]),
        expect: Expect::Exact("abc: (2     ) (2     ) (2     ) :xyz"),
    },
    Case {
        name: "printf-1.2.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [2, 2, 2]),
        expect: Expect::Exact("abc: (    +2) (     2) (     2) :xyz"),
    },
    Case {
        name: "printf-1.2.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [2, 2, 2]),
        expect: Expect::Exact("abc: (000002) (000002) (000002) :xyz"),
    },
    Case {
        name: "printf-1.2.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [2, 2, 2]),
        expect: Expect::Exact("abc: (     2) (     2) (     2) :xyz"),
    },
    Case {
        name: "printf-1.2.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [2, 2, 2]),
        expect: Expect::Exact("abc: (     2) (   0x2) (    02) :xyz"),
    },
    Case {
        name: "printf-1.3.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [5, 5, 5]),
        expect: Expect::Exact("abc: 5 5 5 :xyz"),
    },
    Case {
        name: "printf-1.3.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [5, 5, 5]),
        expect: Expect::Exact("abc: (     5) (     5) (     5) :xyz"),
    },
    Case {
        name: "printf-1.3.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [5, 5, 5]),
        expect: Expect::Exact("abc: (5     ) (5     ) (5     ) :xyz"),
    },
    Case {
        name: "printf-1.3.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [5, 5, 5]),
        expect: Expect::Exact("abc: (    +5) (     5) (     5) :xyz"),
    },
    Case {
        name: "printf-1.3.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [5, 5, 5]),
        expect: Expect::Exact("abc: (000005) (000005) (000005) :xyz"),
    },
    Case {
        name: "printf-1.3.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [5, 5, 5]),
        expect: Expect::Exact("abc: (     5) (     5) (     5) :xyz"),
    },
    Case {
        name: "printf-1.3.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [5, 5, 5]),
        expect: Expect::Exact("abc: (     5) (   0x5) (    05) :xyz"),
    },
    Case {
        name: "printf-1.4.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [10, 10, 10]),
        expect: Expect::Exact("abc: 10 a 12 :xyz"),
    },
    Case {
        name: "printf-1.4.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [10, 10, 10]),
        expect: Expect::Exact("abc: (    10) (     a) (    12) :xyz"),
    },
    Case {
        name: "printf-1.4.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [10, 10, 10]),
        expect: Expect::Exact("abc: (10    ) (a     ) (12    ) :xyz"),
    },
    Case {
        name: "printf-1.4.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [10, 10, 10]),
        expect: Expect::Exact("abc: (   +10) (     a) (    12) :xyz"),
    },
    Case {
        name: "printf-1.4.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [10, 10, 10]),
        expect: Expect::Exact("abc: (000010) (00000a) (000012) :xyz"),
    },
    Case {
        name: "printf-1.4.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [10, 10, 10]),
        expect: Expect::Exact("abc: (    10) (     a) (    12) :xyz"),
    },
    Case {
        name: "printf-1.4.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [10, 10, 10]),
        expect: Expect::Exact("abc: (    10) (   0xa) (   012) :xyz"),
    },
    Case {
        name: "printf-1.5.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [99, 99, 99]),
        expect: Expect::Exact("abc: 99 63 143 :xyz"),
    },
    Case {
        name: "printf-1.5.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [99, 99, 99]),
        expect: Expect::Exact("abc: (    99) (    63) (   143) :xyz"),
    },
    Case {
        name: "printf-1.5.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [99, 99, 99]),
        expect: Expect::Exact("abc: (99    ) (63    ) (143   ) :xyz"),
    },
    Case {
        name: "printf-1.5.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [99, 99, 99]),
        expect: Expect::Exact("abc: (   +99) (    63) (   143) :xyz"),
    },
    Case {
        name: "printf-1.5.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [99, 99, 99]),
        expect: Expect::Exact("abc: (000099) (000063) (000143) :xyz"),
    },
    Case {
        name: "printf-1.5.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [99, 99, 99]),
        expect: Expect::Exact("abc: (    99) (    63) (   143) :xyz"),
    },
    Case {
        name: "printf-1.5.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [99, 99, 99]),
        expect: Expect::Exact("abc: (    99) (  0x63) (  0143) :xyz"),
    },
    Case {
        name: "printf-1.6.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [100, 100, 100]),
        expect: Expect::Exact("abc: 100 64 144 :xyz"),
    },
    Case {
        name: "printf-1.6.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [100, 100, 100]),
        expect: Expect::Exact("abc: (   100) (    64) (   144) :xyz"),
    },
    Case {
        name: "printf-1.6.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [100, 100, 100]),
        expect: Expect::Exact("abc: (100   ) (64    ) (144   ) :xyz"),
    },
    Case {
        name: "printf-1.6.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [100, 100, 100]),
        expect: Expect::Exact("abc: (  +100) (    64) (   144) :xyz"),
    },
    Case {
        name: "printf-1.6.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [100, 100, 100]),
        expect: Expect::Exact("abc: (000100) (000064) (000144) :xyz"),
    },
    Case {
        name: "printf-1.6.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [100, 100, 100]),
        expect: Expect::Exact("abc: (   100) (    64) (   144) :xyz"),
    },
    Case {
        name: "printf-1.6.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [100, 100, 100]),
        expect: Expect::Exact("abc: (   100) (  0x64) (  0144) :xyz"),
    },
    Case {
        name: "printf-1.7.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [1000000, 1000000, 1000000]),
        expect: Expect::Exact("abc: 1000000 f4240 3641100 :xyz"),
    },
    Case {
        name: "printf-1.7.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [1000000, 1000000, 1000000]),
        expect: Expect::Exact("abc: (1000000) ( f4240) (3641100) :xyz"),
    },
    Case {
        name: "printf-1.7.3",
        call: Call::Int(
            b"abc: (%-6d) (%-6x) (%-6o) :xyz",
            [1000000, 1000000, 1000000],
        ),
        expect: Expect::Exact("abc: (1000000) (f4240 ) (3641100) :xyz"),
    },
    Case {
        name: "printf-1.7.4",
        call: Call::Int(
            b"abc: (%+6d) (%+6x) (%+6o) :xyz",
            [1000000, 1000000, 1000000],
        ),
        expect: Expect::Exact("abc: (+1000000) ( f4240) (3641100) :xyz"),
    },
    Case {
        name: "printf-1.7.5",
        call: Call::Int(
            b"abc: (%06d) (%06x) (%06o) :xyz",
            [1000000, 1000000, 1000000],
        ),
        expect: Expect::Exact("abc: (1000000) (0f4240) (3641100) :xyz"),
    },
    Case {
        name: "printf-1.7.6",
        call: Call::Int(
            b"abc: (% 6d) (% 6x) (% 6o) :xyz",
            [1000000, 1000000, 1000000],
        ),
        expect: Expect::Exact("abc: ( 1000000) ( f4240) (3641100) :xyz"),
    },
    Case {
        name: "printf-1.7.7",
        call: Call::Int(
            b"abc: (%#6d) (%#6x) (%#6o) :xyz",
            [1000000, 1000000, 1000000],
        ),
        expect: Expect::Exact("abc: (1000000) (0xf4240) (03641100) :xyz"),
    },
    Case {
        name: "printf-1.8.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [999999999, 999999999, 999999999]),
        expect: Expect::Exact("abc: 999999999 3b9ac9ff 7346544777 :xyz"),
    },
    Case {
        name: "printf-1.8.2",
        call: Call::Int(
            b"abc: (%6d) (%6x) (%6o) :xyz",
            [999999999, 999999999, 999999999],
        ),
        expect: Expect::Exact("abc: (999999999) (3b9ac9ff) (7346544777) :xyz"),
    },
    Case {
        name: "printf-1.8.3",
        call: Call::Int(
            b"abc: (%-6d) (%-6x) (%-6o) :xyz",
            [999999999, 999999999, 999999999],
        ),
        expect: Expect::Exact("abc: (999999999) (3b9ac9ff) (7346544777) :xyz"),
    },
    Case {
        name: "printf-1.8.4",
        call: Call::Int(
            b"abc: (%+6d) (%+6x) (%+6o) :xyz",
            [999999999, 999999999, 999999999],
        ),
        expect: Expect::Exact("abc: (+999999999) (3b9ac9ff) (7346544777) :xyz"),
    },
    Case {
        name: "printf-1.8.5",
        call: Call::Int(
            b"abc: (%06d) (%06x) (%06o) :xyz",
            [999999999, 999999999, 999999999],
        ),
        expect: Expect::Exact("abc: (999999999) (3b9ac9ff) (7346544777) :xyz"),
    },
    Case {
        name: "printf-1.8.6",
        call: Call::Int(
            b"abc: (% 6d) (% 6x) (% 6o) :xyz",
            [999999999, 999999999, 999999999],
        ),
        expect: Expect::Exact("abc: ( 999999999) (3b9ac9ff) (7346544777) :xyz"),
    },
    Case {
        name: "printf-1.8.7",
        call: Call::Int(
            b"abc: (%#6d) (%#6x) (%#6o) :xyz",
            [999999999, 999999999, 999999999],
        ),
        expect: Expect::Exact("abc: (999999999) (0x3b9ac9ff) (07346544777) :xyz"),
    },
    Case {
        name: "printf-1.9.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [0, 0, 0]),
        expect: Expect::Exact("abc: 0 0 0 :xyz"),
    },
    Case {
        name: "printf-1.9.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [0, 0, 0]),
        expect: Expect::Exact("abc: (     0) (     0) (     0) :xyz"),
    },
    Case {
        name: "printf-1.9.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [0, 0, 0]),
        expect: Expect::Exact("abc: (0     ) (0     ) (0     ) :xyz"),
    },
    Case {
        name: "printf-1.9.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [0, 0, 0]),
        expect: Expect::Exact("abc: (    +0) (     0) (     0) :xyz"),
    },
    Case {
        name: "printf-1.9.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [0, 0, 0]),
        expect: Expect::Exact("abc: (000000) (000000) (000000) :xyz"),
    },
    Case {
        name: "printf-1.9.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [0, 0, 0]),
        expect: Expect::Exact("abc: (     0) (     0) (     0) :xyz"),
    },
    Case {
        name: "printf-1.9.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [0, 0, 0]),
        expect: Expect::Exact("abc: (     0) (     0) (     0) :xyz"),
    },
    Case {
        name: "printf-1.10.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [-1, -1, -1]),
        expect: Expect::Exact("abc: -1 ffffffff 37777777777 :xyz"),
    },
    Case {
        name: "printf-1.10.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [-1, -1, -1]),
        expect: Expect::Exact("abc: (    -1) (ffffffff) (37777777777) :xyz"),
    },
    Case {
        name: "printf-1.10.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [-1, -1, -1]),
        expect: Expect::Exact("abc: (-1    ) (ffffffff) (37777777777) :xyz"),
    },
    Case {
        name: "printf-1.10.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [-1, -1, -1]),
        expect: Expect::Exact("abc: (    -1) (ffffffff) (37777777777) :xyz"),
    },
    Case {
        name: "printf-1.10.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [-1, -1, -1]),
        expect: Expect::Exact("abc: (-00001) (ffffffff) (37777777777) :xyz"),
    },
    Case {
        name: "printf-1.10.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [-1, -1, -1]),
        expect: Expect::Exact("abc: (    -1) (ffffffff) (37777777777) :xyz"),
    },
    Case {
        name: "printf-1.10.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [-1, -1, -1]),
        expect: Expect::Exact("abc: (    -1) (0xffffffff) (037777777777) :xyz"),
    },
    Case {
        name: "printf-1.11.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [-2, -2, -2]),
        expect: Expect::Exact("abc: -2 fffffffe 37777777776 :xyz"),
    },
    Case {
        name: "printf-1.11.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [-2, -2, -2]),
        expect: Expect::Exact("abc: (    -2) (fffffffe) (37777777776) :xyz"),
    },
    Case {
        name: "printf-1.11.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [-2, -2, -2]),
        expect: Expect::Exact("abc: (-2    ) (fffffffe) (37777777776) :xyz"),
    },
    Case {
        name: "printf-1.11.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [-2, -2, -2]),
        expect: Expect::Exact("abc: (    -2) (fffffffe) (37777777776) :xyz"),
    },
    Case {
        name: "printf-1.11.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [-2, -2, -2]),
        expect: Expect::Exact("abc: (-00002) (fffffffe) (37777777776) :xyz"),
    },
    Case {
        name: "printf-1.11.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [-2, -2, -2]),
        expect: Expect::Exact("abc: (    -2) (fffffffe) (37777777776) :xyz"),
    },
    Case {
        name: "printf-1.11.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [-2, -2, -2]),
        expect: Expect::Exact("abc: (    -2) (0xfffffffe) (037777777776) :xyz"),
    },
    Case {
        name: "printf-1.12.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [-5, -5, -5]),
        expect: Expect::Exact("abc: -5 fffffffb 37777777773 :xyz"),
    },
    Case {
        name: "printf-1.12.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [-5, -5, -5]),
        expect: Expect::Exact("abc: (    -5) (fffffffb) (37777777773) :xyz"),
    },
    Case {
        name: "printf-1.12.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [-5, -5, -5]),
        expect: Expect::Exact("abc: (-5    ) (fffffffb) (37777777773) :xyz"),
    },
    Case {
        name: "printf-1.12.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [-5, -5, -5]),
        expect: Expect::Exact("abc: (    -5) (fffffffb) (37777777773) :xyz"),
    },
    Case {
        name: "printf-1.12.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [-5, -5, -5]),
        expect: Expect::Exact("abc: (-00005) (fffffffb) (37777777773) :xyz"),
    },
    Case {
        name: "printf-1.12.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [-5, -5, -5]),
        expect: Expect::Exact("abc: (    -5) (fffffffb) (37777777773) :xyz"),
    },
    Case {
        name: "printf-1.12.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [-5, -5, -5]),
        expect: Expect::Exact("abc: (    -5) (0xfffffffb) (037777777773) :xyz"),
    },
    Case {
        name: "printf-1.13.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [-10, -10, -10]),
        expect: Expect::Exact("abc: -10 fffffff6 37777777766 :xyz"),
    },
    Case {
        name: "printf-1.13.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [-10, -10, -10]),
        expect: Expect::Exact("abc: (   -10) (fffffff6) (37777777766) :xyz"),
    },
    Case {
        name: "printf-1.13.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [-10, -10, -10]),
        expect: Expect::Exact("abc: (-10   ) (fffffff6) (37777777766) :xyz"),
    },
    Case {
        name: "printf-1.13.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [-10, -10, -10]),
        expect: Expect::Exact("abc: (   -10) (fffffff6) (37777777766) :xyz"),
    },
    Case {
        name: "printf-1.13.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [-10, -10, -10]),
        expect: Expect::Exact("abc: (-00010) (fffffff6) (37777777766) :xyz"),
    },
    Case {
        name: "printf-1.13.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [-10, -10, -10]),
        expect: Expect::Exact("abc: (   -10) (fffffff6) (37777777766) :xyz"),
    },
    Case {
        name: "printf-1.13.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [-10, -10, -10]),
        expect: Expect::Exact("abc: (   -10) (0xfffffff6) (037777777766) :xyz"),
    },
    Case {
        name: "printf-1.14.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [-99, -99, -99]),
        expect: Expect::Exact("abc: -99 ffffff9d 37777777635 :xyz"),
    },
    Case {
        name: "printf-1.14.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [-99, -99, -99]),
        expect: Expect::Exact("abc: (   -99) (ffffff9d) (37777777635) :xyz"),
    },
    Case {
        name: "printf-1.14.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [-99, -99, -99]),
        expect: Expect::Exact("abc: (-99   ) (ffffff9d) (37777777635) :xyz"),
    },
    Case {
        name: "printf-1.14.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [-99, -99, -99]),
        expect: Expect::Exact("abc: (   -99) (ffffff9d) (37777777635) :xyz"),
    },
    Case {
        name: "printf-1.14.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [-99, -99, -99]),
        expect: Expect::Exact("abc: (-00099) (ffffff9d) (37777777635) :xyz"),
    },
    Case {
        name: "printf-1.14.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [-99, -99, -99]),
        expect: Expect::Exact("abc: (   -99) (ffffff9d) (37777777635) :xyz"),
    },
    Case {
        name: "printf-1.14.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [-99, -99, -99]),
        expect: Expect::Exact("abc: (   -99) (0xffffff9d) (037777777635) :xyz"),
    },
    Case {
        name: "printf-1.15.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [-100, -100, -100]),
        expect: Expect::Exact("abc: -100 ffffff9c 37777777634 :xyz"),
    },
    Case {
        name: "printf-1.15.2",
        call: Call::Int(b"abc: (%6d) (%6x) (%6o) :xyz", [-100, -100, -100]),
        expect: Expect::Exact("abc: (  -100) (ffffff9c) (37777777634) :xyz"),
    },
    Case {
        name: "printf-1.15.3",
        call: Call::Int(b"abc: (%-6d) (%-6x) (%-6o) :xyz", [-100, -100, -100]),
        expect: Expect::Exact("abc: (-100  ) (ffffff9c) (37777777634) :xyz"),
    },
    Case {
        name: "printf-1.15.4",
        call: Call::Int(b"abc: (%+6d) (%+6x) (%+6o) :xyz", [-100, -100, -100]),
        expect: Expect::Exact("abc: (  -100) (ffffff9c) (37777777634) :xyz"),
    },
    Case {
        name: "printf-1.15.5",
        call: Call::Int(b"abc: (%06d) (%06x) (%06o) :xyz", [-100, -100, -100]),
        expect: Expect::Exact("abc: (-00100) (ffffff9c) (37777777634) :xyz"),
    },
    Case {
        name: "printf-1.15.6",
        call: Call::Int(b"abc: (% 6d) (% 6x) (% 6o) :xyz", [-100, -100, -100]),
        expect: Expect::Exact("abc: (  -100) (ffffff9c) (37777777634) :xyz"),
    },
    Case {
        name: "printf-1.15.7",
        call: Call::Int(b"abc: (%#6d) (%#6x) (%#6o) :xyz", [-100, -100, -100]),
        expect: Expect::Exact("abc: (  -100) (0xffffff9c) (037777777634) :xyz"),
    },
    Case {
        name: "printf-1.16.1",
        call: Call::Int(b"abc: %d %x %o :xyz", [-9999999, -9999999, -9999999]),
        expect: Expect::Exact("abc: -9999999 ff676981 37731664601 :xyz"),
    },
    Case {
        name: "printf-1.16.2",
        call: Call::Int(
            b"abc: (%6d) (%6x) (%6o) :xyz",
            [-9999999, -9999999, -9999999],
        ),
        expect: Expect::Exact("abc: (-9999999) (ff676981) (37731664601) :xyz"),
    },
    Case {
        name: "printf-1.16.3",
        call: Call::Int(
            b"abc: (%-6d) (%-6x) (%-6o) :xyz",
            [-9999999, -9999999, -9999999],
        ),
        expect: Expect::Exact("abc: (-9999999) (ff676981) (37731664601) :xyz"),
    },
    Case {
        name: "printf-1.16.4",
        call: Call::Int(
            b"abc: (%+6d) (%+6x) (%+6o) :xyz",
            [-9999999, -9999999, -9999999],
        ),
        expect: Expect::Exact("abc: (-9999999) (ff676981) (37731664601) :xyz"),
    },
    Case {
        name: "printf-1.16.5",
        call: Call::Int(
            b"abc: (%06d) (%06x) (%06o) :xyz",
            [-9999999, -9999999, -9999999],
        ),
        expect: Expect::Exact("abc: (-9999999) (ff676981) (37731664601) :xyz"),
    },
    Case {
        name: "printf-1.16.6",
        call: Call::Int(
            b"abc: (% 6d) (% 6x) (% 6o) :xyz",
            [-9999999, -9999999, -9999999],
        ),
        expect: Expect::Exact("abc: (-9999999) (ff676981) (37731664601) :xyz"),
    },
    Case {
        name: "printf-1.16.7",
        call: Call::Int(
            b"abc: (%#6d) (%#6x) (%#6o) :xyz",
            [-9999999, -9999999, -9999999],
        ),
        expect: Expect::Exact("abc: (-9999999) (0xff676981) (037731664601) :xyz"),
    },
    Case {
        name: "printf-1.17.1",
        call: Call::Int(b"abd: %2147483647d %2147483647x %2147483647o", [1, 1, 1]),
        expect: Expect::Exact(""),
    },
    Case {
        name: "printf-1.17.2",
        call: Call::Int(b"abd: %*d %x", [2147483647, 1, 1]),
        expect: Expect::Exact(""),
    },
    Case {
        name: "printf-1.17.3",
        call: Call::Int(b"abd: %*d %x", [-2147483648, 1, 1]),
        expect: Expect::Exact("abd: 1 1"),
    },
    Case {
        name: "printf-2.1.1.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 1, 1, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.0) :xyz"),
    },
    Case {
        name: "printf-2.1.1.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (1.0e-03) :xyz"),
    },
    Case {
        name: "printf-2.1.1.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.001) :xyz"),
    },
    Case {
        name: "printf-2.1.1.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 1 1 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.1.1.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 1 1 (0.00100000) :xyz"),
    },
    Case {
        name: "printf-2.1.1.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 1 1 (000000.001) :xyz"),
    },
    Case {
        name: "printf-2.1.1.7",
        call: Call::Double(b"abc: %d %d (%1.1f) :xyz", 1, 1, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 1 1 (0.0) :xyz"),
    },
    Case {
        name: "printf-2.1.1.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 1 1 (1.0e-03) :xyz"),
    },
    Case {
        name: "printf-2.1.1.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 1 1 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.1.2.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 1, 1, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (0.0) :xyz"),
    },
    Case {
        name: "printf-2.1.2.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1.0e-20) :xyz"),
    },
    Case {
        name: "printf-2.1.2.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.1.2.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 1 1 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.1.2.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 1 1 (1.00000e-20) :xyz"),
    },
    Case {
        name: "printf-2.1.2.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 1 1 (000001e-20) :xyz"),
    },
    Case {
        name: "printf-2.1.2.7",
        call: Call::Double(b"abc: %d %d (%1.1f) :xyz", 1, 1, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 1 1 (0.0) :xyz"),
    },
    Case {
        name: "printf-2.1.2.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 1 1 (1.0e-20) :xyz"),
    },
    Case {
        name: "printf-2.1.2.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 1 1 (1e-20) :xyz"),
    },
    // (inside `if $SQLITE_MAX_LENGTH<=[expr 1000*1000*1000]`)
    Case {
        name: "printf-2.1.2.10",
        call: Call::Double(b"abc: %*.*f", 2000000000, 1000000000, 0x3bc79ca10c924223),
        expect: Expect::Exact(""),
    },
    Case {
        name: "printf-2.1.3.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 1, 1, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.0) :xyz"),
    },
    Case {
        name: "printf-2.1.3.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.0e+00) :xyz"),
    },
    Case {
        name: "printf-2.1.3.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1) :xyz"),
    },
    Case {
        name: "printf-2.1.3.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 1 1 (1) :xyz"),
    },
    Case {
        name: "printf-2.1.3.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 1 1 (1.00000) :xyz"),
    },
    Case {
        name: "printf-2.1.3.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 1 1 (0000000001) :xyz"),
    },
    Case {
        name: "printf-2.1.3.7",
        call: Call::Double(b"abc: %d %d (%1.1f) :xyz", 1, 1, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 1 1 (1.0) :xyz"),
    },
    Case {
        name: "printf-2.1.3.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 1 1 (1.0e+00) :xyz"),
    },
    Case {
        name: "printf-2.1.3.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 1 1 (1) :xyz"),
    },
    Case {
        name: "printf-2.1.4.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 1, 1, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.0) :xyz"),
    },
    Case {
        name: "printf-2.1.4.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.0e+00) :xyz"),
    },
    Case {
        name: "printf-2.1.4.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0x0000000000000000),
        expect: Expect::Exact("abc: (0) :xyz"),
    },
    Case {
        name: "printf-2.1.4.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0x0000000000000000),
        expect: Expect::Exact("abc: 1 1 (0) :xyz"),
    },
    Case {
        name: "printf-2.1.4.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0x0000000000000000),
        expect: Expect::Exact("abc: 1 1 (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.1.4.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0x0000000000000000),
        expect: Expect::Exact("abc: 1 1 (0000000000) :xyz"),
    },
    Case {
        name: "printf-2.1.4.7",
        call: Call::Double(b"abc: %d %d (%1.1f) :xyz", 1, 1, 0x0000000000000000),
        expect: Expect::Exact("abc: 1 1 (0.0) :xyz"),
    },
    Case {
        name: "printf-2.1.4.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0x0000000000000000),
        expect: Expect::Exact("abc: 1 1 (0.0e+00) :xyz"),
    },
    Case {
        name: "printf-2.1.4.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0x0000000000000000),
        expect: Expect::Exact("abc: 1 1 (0) :xyz"),
    },
    Case {
        name: "printf-2.1.5.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 1, 1, 0x4059000000000000),
        expect: Expect::Exact("abc: (100.0) :xyz"),
    },
    Case {
        name: "printf-2.1.5.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0x4059000000000000),
        expect: Expect::Exact("abc: (1.0e+02) :xyz"),
    },
    Case {
        name: "printf-2.1.5.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0x4059000000000000),
        expect: Expect::Exact("abc: (1e+02) :xyz"),
    },
    Case {
        name: "printf-2.1.5.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0x4059000000000000),
        expect: Expect::Exact("abc: 1 1 (100) :xyz"),
    },
    Case {
        name: "printf-2.1.5.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0x4059000000000000),
        expect: Expect::Exact("abc: 1 1 (100.000) :xyz"),
    },
    Case {
        name: "printf-2.1.5.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0x4059000000000000),
        expect: Expect::Exact("abc: 1 1 (0000000100) :xyz"),
    },
    Case {
        name: "printf-2.1.5.7",
        call: Call::Double(b"abc: %d %d (%1.1f) :xyz", 1, 1, 0x4059000000000000),
        expect: Expect::Exact("abc: 1 1 (100.0) :xyz"),
    },
    Case {
        name: "printf-2.1.5.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0x4059000000000000),
        expect: Expect::Exact("abc: 1 1 (1.0e+02) :xyz"),
    },
    Case {
        name: "printf-2.1.5.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0x4059000000000000),
        expect: Expect::Exact("abc: 1 1 (1e+02) :xyz"),
    },
    Case {
        name: "printf-2.1.6.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 1, 1, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (10.0) :xyz"),
    },
    Case {
        name: "printf-2.1.6.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (1.0e+01) :xyz"),
    },
    Case {
        name: "printf-2.1.6.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (1e+01) :xyz"),
    },
    Case {
        name: "printf-2.1.6.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 1 1 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.1.6.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 1 1 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.1.6.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 1 1 (0009.99999) :xyz"),
    },
    Case {
        name: "printf-2.1.6.7",
        call: Call::Double(b"abc: %d %d (%1.1f) :xyz", 1, 1, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 1 1 (10.0) :xyz"),
    },
    Case {
        name: "printf-2.1.6.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 1 1 (1.0e+01) :xyz"),
    },
    Case {
        name: "printf-2.1.6.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 1 1 (1e+01) :xyz"),
    },
    Case {
        name: "printf-2.1.7.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 1, 1, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.0) :xyz"),
    },
    Case {
        name: "printf-2.1.7.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-5.4e-03) :xyz"),
    },
    Case {
        name: "printf-2.1.7.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.005) :xyz"),
    },
    Case {
        name: "printf-2.1.7.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 1 1 (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.1.7.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 1 1 (-0.00543000) :xyz"),
    },
    Case {
        name: "printf-2.1.7.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 1 1 (-000.00543) :xyz"),
    },
    Case {
        name: "printf-2.1.7.7",
        call: Call::Double(b"abc: %d %d (%1.1f) :xyz", 1, 1, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 1 1 (-0.0) :xyz"),
    },
    Case {
        name: "printf-2.1.7.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 1 1 (-5.4e-03) :xyz"),
    },
    Case {
        name: "printf-2.1.7.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 1 1 (-0.005) :xyz"),
    },
    Case {
        name: "printf-2.1.8.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 1, 1, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.0) :xyz"),
    },
    Case {
        name: "printf-2.1.8.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.0e+00) :xyz"),
    },
    Case {
        name: "printf-2.1.8.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1) :xyz"),
    },
    Case {
        name: "printf-2.1.8.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0xbff0000000000000),
        expect: Expect::Exact("abc: 1 1 (-1) :xyz"),
    },
    Case {
        name: "printf-2.1.8.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0xbff0000000000000),
        expect: Expect::Exact("abc: 1 1 (-1.00000) :xyz"),
    },
    Case {
        name: "printf-2.1.8.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0xbff0000000000000),
        expect: Expect::Exact("abc: 1 1 (-000000001) :xyz"),
    },
    Case {
        name: "printf-2.1.8.7",
        call: Call::Double(b"abc: %d %d (%1.1f) :xyz", 1, 1, 0xbff0000000000000),
        expect: Expect::Exact("abc: 1 1 (-1.0) :xyz"),
    },
    Case {
        name: "printf-2.1.8.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0xbff0000000000000),
        expect: Expect::Exact("abc: 1 1 (-1.0e+00) :xyz"),
    },
    Case {
        name: "printf-2.1.8.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0xbff0000000000000),
        expect: Expect::Exact("abc: 1 1 (-1) :xyz"),
    },
    Case {
        name: "printf-2.1.9.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 1, 1, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-100.0) :xyz"),
    },
    Case {
        name: "printf-2.1.9.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-1.0e+02) :xyz"),
    },
    Case {
        name: "printf-2.1.9.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-1e+02) :xyz"),
    },
    Case {
        name: "printf-2.1.9.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 1 1 (-100) :xyz"),
    },
    Case {
        name: "printf-2.1.9.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 1 1 (-100.000) :xyz"),
    },
    Case {
        name: "printf-2.1.9.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 1 1 (-000000100) :xyz"),
    },
    Case {
        name: "printf-2.1.9.7",
        call: Call::Double(b"abc: %d %d (%1.1f) :xyz", 1, 1, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 1 1 (-100.0) :xyz"),
    },
    Case {
        name: "printf-2.1.9.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 1 1 (-1.0e+02) :xyz"),
    },
    Case {
        name: "printf-2.1.9.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 1 1 (-1e+02) :xyz"),
    },
    Case {
        name: "printf-2.1.10.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 1, 1, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3140000000.0) :xyz"),
    },
    Case {
        name: "printf-2.1.10.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.1e+09) :xyz"),
    },
    Case {
        name: "printf-2.1.10.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3e+09) :xyz"),
    },
    Case {
        name: "printf-2.1.10.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0x41e7651320000000),
        expect: Expect::Exact("abc: 1 1 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.1.10.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0x41e7651320000000),
        expect: Expect::Exact("abc: 1 1 (3.14000e+09) :xyz"),
    },
    Case {
        name: "printf-2.1.10.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0x41e7651320000000),
        expect: Expect::Exact("abc: 1 1 (003.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.1.10.7",
        call: Call::Double(b"abc: %d %d (%1.1f) :xyz", 1, 1, 0x41e7651320000000),
        expect: Expect::Exact("abc: 1 1 (3140000000.0) :xyz"),
    },
    Case {
        name: "printf-2.1.10.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0x41e7651320000000),
        expect: Expect::Exact("abc: 1 1 (3.1e+09) :xyz"),
    },
    Case {
        name: "printf-2.1.10.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0x41e7651320000000),
        expect: Expect::Exact("abc: 1 1 (3e+09) :xyz"),
    },
    Case {
        name: "printf-2.1.11.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.7e+88) :xyz"),
    },
    Case {
        name: "printf-2.1.11.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-5e+88) :xyz"),
    },
    Case {
        name: "printf-2.1.11.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 1 1 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.1.11.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 1 1 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.1.11.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 1 1 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.1.11.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 1 1 (-4.7e+88) :xyz"),
    },
    Case {
        name: "printf-2.1.11.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 1 1 (-5e+88) :xyz"),
    },
    Case {
        name: "printf-2.1.12.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.9e+143) :xyz"),
    },
    Case {
        name: "printf-2.1.12.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (1e+144) :xyz"),
    },
    Case {
        name: "printf-2.1.12.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 1 1 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.1.12.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 1 1 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.1.12.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 1 1 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.1.12.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 1 1 (9.9e+143) :xyz"),
    },
    Case {
        name: "printf-2.1.12.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 1 1 (1e+144) :xyz"),
    },
    Case {
        name: "printf-2.1.13.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 1, 1, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-0.0) :xyz"),
    },
    Case {
        name: "printf-2.1.13.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.3e-09) :xyz"),
    },
    Case {
        name: "printf-2.1.13.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6e-09) :xyz"),
    },
    Case {
        name: "printf-2.1.13.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 1 1 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.1.13.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 1 1 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.1.13.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 1 1 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.1.13.7",
        call: Call::Double(b"abc: %d %d (%1.1f) :xyz", 1, 1, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 1 1 (-0.0) :xyz"),
    },
    Case {
        name: "printf-2.1.13.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 1 1 (-6.3e-09) :xyz"),
    },
    Case {
        name: "printf-2.1.13.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 1 1 (-6e-09) :xyz"),
    },
    Case {
        name: "printf-2.1.14.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 1, 1, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (0.0) :xyz"),
    },
    Case {
        name: "printf-2.1.14.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 1, 1, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.4e-110) :xyz"),
    },
    Case {
        name: "printf-2.1.14.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 1, 1, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3e-110) :xyz"),
    },
    Case {
        name: "printf-2.1.14.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 1, 1, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 1 1 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.1.14.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 1, 1, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 1 1 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.1.14.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 1, 1, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 1 1 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.1.14.7",
        call: Call::Double(b"abc: %d %d (%1.1f) :xyz", 1, 1, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 1 1 (0.0) :xyz"),
    },
    Case {
        name: "printf-2.1.14.8",
        call: Call::Double(b"abc: %d %d (%1.1e) :xyz", 1, 1, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 1 1 (3.4e-110) :xyz"),
    },
    Case {
        name: "printf-2.1.14.9",
        call: Call::Double(b"abc: %d %d (%1.1g) :xyz", 1, 1, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 1 1 (3e-110) :xyz"),
    },
    Case {
        name: "printf-2.2.1.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 5, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.00100) :xyz"),
    },
    Case {
        name: "printf-2.2.1.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (1.00000e-03) :xyz"),
    },
    Case {
        name: "printf-2.2.1.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.001) :xyz"),
    },
    Case {
        name: "printf-2.2.1.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 5 5 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.2.1.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 5 5 (0.00100000) :xyz"),
    },
    Case {
        name: "printf-2.2.1.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 5 5 (000000.001) :xyz"),
    },
    Case {
        name: "printf-2.2.1.7",
        call: Call::Double(b"abc: %d %d (%5.5f) :xyz", 5, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 5 5 (0.00100) :xyz"),
    },
    Case {
        name: "printf-2.2.1.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 5 5 (1.00000e-03) :xyz"),
    },
    Case {
        name: "printf-2.2.1.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 5 5 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.2.2.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 5, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.2.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1.00000e-20) :xyz"),
    },
    Case {
        name: "printf-2.2.2.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.2.2.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 5 5 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.2.2.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 5 5 (1.00000e-20) :xyz"),
    },
    Case {
        name: "printf-2.2.2.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 5 5 (000001e-20) :xyz"),
    },
    Case {
        name: "printf-2.2.2.7",
        call: Call::Double(b"abc: %d %d (%5.5f) :xyz", 5, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 5 5 (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.2.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 5 5 (1.00000e-20) :xyz"),
    },
    Case {
        name: "printf-2.2.2.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 5 5 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.2.3.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 5, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.3.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.00000e+00) :xyz"),
    },
    Case {
        name: "printf-2.2.3.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (    1) :xyz"),
    },
    Case {
        name: "printf-2.2.3.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 5 5 (1) :xyz"),
    },
    Case {
        name: "printf-2.2.3.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 5 5 (1.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.3.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 5 5 (0000000001) :xyz"),
    },
    Case {
        name: "printf-2.2.3.7",
        call: Call::Double(b"abc: %d %d (%5.5f) :xyz", 5, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 5 5 (1.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.3.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 5 5 (1.00000e+00) :xyz"),
    },
    Case {
        name: "printf-2.2.3.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 5 5 (    1) :xyz"),
    },
    Case {
        name: "printf-2.2.4.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 5, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.4.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.00000e+00) :xyz"),
    },
    Case {
        name: "printf-2.2.4.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: (    0) :xyz"),
    },
    Case {
        name: "printf-2.2.4.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: 5 5 (0) :xyz"),
    },
    Case {
        name: "printf-2.2.4.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: 5 5 (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.4.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: 5 5 (0000000000) :xyz"),
    },
    Case {
        name: "printf-2.2.4.7",
        call: Call::Double(b"abc: %d %d (%5.5f) :xyz", 5, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: 5 5 (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.4.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: 5 5 (0.00000e+00) :xyz"),
    },
    Case {
        name: "printf-2.2.4.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: 5 5 (    0) :xyz"),
    },
    Case {
        name: "printf-2.2.5.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 5, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: (100.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.5.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: (1.00000e+02) :xyz"),
    },
    Case {
        name: "printf-2.2.5.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: (  100) :xyz"),
    },
    Case {
        name: "printf-2.2.5.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: 5 5 (100) :xyz"),
    },
    Case {
        name: "printf-2.2.5.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: 5 5 (100.000) :xyz"),
    },
    Case {
        name: "printf-2.2.5.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: 5 5 (0000000100) :xyz"),
    },
    Case {
        name: "printf-2.2.5.7",
        call: Call::Double(b"abc: %d %d (%5.5f) :xyz", 5, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: 5 5 (100.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.5.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: 5 5 (1.00000e+02) :xyz"),
    },
    Case {
        name: "printf-2.2.5.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: 5 5 (  100) :xyz"),
    },
    Case {
        name: "printf-2.2.6.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 5, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.2.6.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (9.99999e+00) :xyz"),
    },
    Case {
        name: "printf-2.2.6.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (   10) :xyz"),
    },
    Case {
        name: "printf-2.2.6.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 5 5 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.2.6.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 5 5 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.2.6.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 5 5 (0009.99999) :xyz"),
    },
    Case {
        name: "printf-2.2.6.7",
        call: Call::Double(b"abc: %d %d (%5.5f) :xyz", 5, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 5 5 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.2.6.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 5 5 (9.99999e+00) :xyz"),
    },
    Case {
        name: "printf-2.2.6.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 5 5 (   10) :xyz"),
    },
    Case {
        name: "printf-2.2.7.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 5, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.2.7.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-5.43000e-03) :xyz"),
    },
    Case {
        name: "printf-2.2.7.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.2.7.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 5 5 (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.2.7.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 5 5 (-0.00543000) :xyz"),
    },
    Case {
        name: "printf-2.2.7.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 5 5 (-000.00543) :xyz"),
    },
    Case {
        name: "printf-2.2.7.7",
        call: Call::Double(b"abc: %d %d (%5.5f) :xyz", 5, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 5 5 (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.2.7.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 5 5 (-5.43000e-03) :xyz"),
    },
    Case {
        name: "printf-2.2.7.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 5 5 (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.2.8.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 5, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.8.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.00000e+00) :xyz"),
    },
    Case {
        name: "printf-2.2.8.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: (   -1) :xyz"),
    },
    Case {
        name: "printf-2.2.8.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: 5 5 (-1) :xyz"),
    },
    Case {
        name: "printf-2.2.8.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: 5 5 (-1.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.8.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: 5 5 (-000000001) :xyz"),
    },
    Case {
        name: "printf-2.2.8.7",
        call: Call::Double(b"abc: %d %d (%5.5f) :xyz", 5, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: 5 5 (-1.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.8.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: 5 5 (-1.00000e+00) :xyz"),
    },
    Case {
        name: "printf-2.2.8.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: 5 5 (   -1) :xyz"),
    },
    Case {
        name: "printf-2.2.9.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 5, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-99.99999) :xyz"),
    },
    Case {
        name: "printf-2.2.9.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-1.00000e+02) :xyz"),
    },
    Case {
        name: "printf-2.2.9.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: ( -100) :xyz"),
    },
    Case {
        name: "printf-2.2.9.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 5 5 (-100) :xyz"),
    },
    Case {
        name: "printf-2.2.9.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 5 5 (-100.000) :xyz"),
    },
    Case {
        name: "printf-2.2.9.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 5 5 (-000000100) :xyz"),
    },
    Case {
        name: "printf-2.2.9.7",
        call: Call::Double(b"abc: %d %d (%5.5f) :xyz", 5, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 5 5 (-99.99999) :xyz"),
    },
    Case {
        name: "printf-2.2.9.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 5 5 (-1.00000e+02) :xyz"),
    },
    Case {
        name: "printf-2.2.9.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 5 5 ( -100) :xyz"),
    },
    Case {
        name: "printf-2.2.10.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 5, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3140000000.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.10.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.14000e+09) :xyz"),
    },
    Case {
        name: "printf-2.2.10.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.2.10.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: 5 5 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.2.10.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: 5 5 (3.14000e+09) :xyz"),
    },
    Case {
        name: "printf-2.2.10.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: 5 5 (003.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.2.10.7",
        call: Call::Double(b"abc: %d %d (%5.5f) :xyz", 5, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: 5 5 (3140000000.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.10.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: 5 5 (3.14000e+09) :xyz"),
    },
    Case {
        name: "printf-2.2.10.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: 5 5 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.2.11.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.2.11.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.7273e+88) :xyz"),
    },
    Case {
        name: "printf-2.2.11.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 5 5 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.2.11.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 5 5 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.2.11.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 5 5 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.2.11.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 5 5 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.2.11.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 5 5 (-4.7273e+88) :xyz"),
    },
    Case {
        name: "printf-2.2.12.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.2.12.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.8799e+143) :xyz"),
    },
    Case {
        name: "printf-2.2.12.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 5 5 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.2.12.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 5 5 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.2.12.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 5 5 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.2.12.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 5 5 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.2.12.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 5 5 (9.8799e+143) :xyz"),
    },
    Case {
        name: "printf-2.2.13.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 5, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-0.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.13.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.2.13.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.2873e-09) :xyz"),
    },
    Case {
        name: "printf-2.2.13.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 5 5 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.2.13.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 5 5 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.2.13.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 5 5 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.2.13.7",
        call: Call::Double(b"abc: %d %d (%5.5f) :xyz", 5, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 5 5 (-0.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.13.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 5 5 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.2.13.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 5 5 (-6.2873e-09) :xyz"),
    },
    Case {
        name: "printf-2.2.14.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 5, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.14.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 5, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.2.14.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 5, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.3883e-110) :xyz"),
    },
    Case {
        name: "printf-2.2.14.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 5, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 5 5 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.2.14.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 5, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 5 5 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.2.14.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 5, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 5 5 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.2.14.7",
        call: Call::Double(b"abc: %d %d (%5.5f) :xyz", 5, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 5 5 (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.2.14.8",
        call: Call::Double(b"abc: %d %d (%5.5e) :xyz", 5, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 5 5 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.2.14.9",
        call: Call::Double(b"abc: %d %d (%5.5g) :xyz", 5, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 5 5 (3.3883e-110) :xyz"),
    },
    Case {
        name: "printf-2.3.1.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 10, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.0010000000) :xyz"),
    },
    Case {
        name: "printf-2.3.1.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (1.0000000000e-03) :xyz"),
    },
    Case {
        name: "printf-2.3.1.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (     0.001) :xyz"),
    },
    Case {
        name: "printf-2.3.1.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 10 10 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.3.1.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 10 10 (0.00100000) :xyz"),
    },
    Case {
        name: "printf-2.3.1.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 10 10 (000000.001) :xyz"),
    },
    Case {
        name: "printf-2.3.1.7",
        call: Call::Double(b"abc: %d %d (%10.10f) :xyz", 10, 10, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 10 10 (0.0010000000) :xyz"),
    },
    Case {
        name: "printf-2.3.1.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 10 10 (1.0000000000e-03) :xyz"),
    },
    Case {
        name: "printf-2.3.1.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 10 10 (     0.001) :xyz"),
    },
    Case {
        name: "printf-2.3.2.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 10, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (0.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.2.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1.0000000000e-20) :xyz"),
    },
    Case {
        name: "printf-2.3.2.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (     1e-20) :xyz"),
    },
    Case {
        name: "printf-2.3.2.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 10 10 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.3.2.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 10 10 (1.00000e-20) :xyz"),
    },
    Case {
        name: "printf-2.3.2.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 10 10 (000001e-20) :xyz"),
    },
    Case {
        name: "printf-2.3.2.7",
        call: Call::Double(b"abc: %d %d (%10.10f) :xyz", 10, 10, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 10 10 (0.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.2.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 10 10 (1.0000000000e-20) :xyz"),
    },
    Case {
        name: "printf-2.3.2.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 10 10 (     1e-20) :xyz"),
    },
    Case {
        name: "printf-2.3.3.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 10, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.3.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.0000000000e+00) :xyz"),
    },
    Case {
        name: "printf-2.3.3.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (         1) :xyz"),
    },
    Case {
        name: "printf-2.3.3.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 10 10 (1) :xyz"),
    },
    Case {
        name: "printf-2.3.3.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 10 10 (1.00000) :xyz"),
    },
    Case {
        name: "printf-2.3.3.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 10 10 (0000000001) :xyz"),
    },
    Case {
        name: "printf-2.3.3.7",
        call: Call::Double(b"abc: %d %d (%10.10f) :xyz", 10, 10, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 10 10 (1.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.3.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 10 10 (1.0000000000e+00) :xyz"),
    },
    Case {
        name: "printf-2.3.3.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 10 10 (         1) :xyz"),
    },
    Case {
        name: "printf-2.3.4.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 10, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.4.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.0000000000e+00) :xyz"),
    },
    Case {
        name: "printf-2.3.4.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0x0000000000000000),
        expect: Expect::Exact("abc: (         0) :xyz"),
    },
    Case {
        name: "printf-2.3.4.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0x0000000000000000),
        expect: Expect::Exact("abc: 10 10 (0) :xyz"),
    },
    Case {
        name: "printf-2.3.4.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0x0000000000000000),
        expect: Expect::Exact("abc: 10 10 (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.3.4.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0x0000000000000000),
        expect: Expect::Exact("abc: 10 10 (0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.4.7",
        call: Call::Double(b"abc: %d %d (%10.10f) :xyz", 10, 10, 0x0000000000000000),
        expect: Expect::Exact("abc: 10 10 (0.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.4.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0x0000000000000000),
        expect: Expect::Exact("abc: 10 10 (0.0000000000e+00) :xyz"),
    },
    Case {
        name: "printf-2.3.4.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0x0000000000000000),
        expect: Expect::Exact("abc: 10 10 (         0) :xyz"),
    },
    Case {
        name: "printf-2.3.5.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 10, 0x4059000000000000),
        expect: Expect::Exact("abc: (100.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.5.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0x4059000000000000),
        expect: Expect::Exact("abc: (1.0000000000e+02) :xyz"),
    },
    Case {
        name: "printf-2.3.5.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0x4059000000000000),
        expect: Expect::Exact("abc: (       100) :xyz"),
    },
    Case {
        name: "printf-2.3.5.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0x4059000000000000),
        expect: Expect::Exact("abc: 10 10 (100) :xyz"),
    },
    Case {
        name: "printf-2.3.5.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0x4059000000000000),
        expect: Expect::Exact("abc: 10 10 (100.000) :xyz"),
    },
    Case {
        name: "printf-2.3.5.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0x4059000000000000),
        expect: Expect::Exact("abc: 10 10 (0000000100) :xyz"),
    },
    Case {
        name: "printf-2.3.5.7",
        call: Call::Double(b"abc: %d %d (%10.10f) :xyz", 10, 10, 0x4059000000000000),
        expect: Expect::Exact("abc: 10 10 (100.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.5.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0x4059000000000000),
        expect: Expect::Exact("abc: 10 10 (1.0000000000e+02) :xyz"),
    },
    Case {
        name: "printf-2.3.5.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0x4059000000000000),
        expect: Expect::Exact("abc: 10 10 (       100) :xyz"),
    },
    Case {
        name: "printf-2.3.6.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 10, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (9.9999900000) :xyz"),
    },
    Case {
        name: "printf-2.3.6.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (9.9999900000e+00) :xyz"),
    },
    Case {
        name: "printf-2.3.6.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (   9.99999) :xyz"),
    },
    Case {
        name: "printf-2.3.6.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 10 10 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.3.6.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 10 10 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.3.6.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 10 10 (0009.99999) :xyz"),
    },
    Case {
        name: "printf-2.3.6.7",
        call: Call::Double(b"abc: %d %d (%10.10f) :xyz", 10, 10, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 10 10 (9.9999900000) :xyz"),
    },
    Case {
        name: "printf-2.3.6.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 10 10 (9.9999900000e+00) :xyz"),
    },
    Case {
        name: "printf-2.3.6.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 10 10 (   9.99999) :xyz"),
    },
    Case {
        name: "printf-2.3.7.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 10, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.0054300000) :xyz"),
    },
    Case {
        name: "printf-2.3.7.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-5.4300000000e-03) :xyz"),
    },
    Case {
        name: "printf-2.3.7.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (  -0.00543) :xyz"),
    },
    Case {
        name: "printf-2.3.7.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 10 10 (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.3.7.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 10 10 (-0.00543000) :xyz"),
    },
    Case {
        name: "printf-2.3.7.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 10 10 (-000.00543) :xyz"),
    },
    Case {
        name: "printf-2.3.7.7",
        call: Call::Double(b"abc: %d %d (%10.10f) :xyz", 10, 10, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 10 10 (-0.0054300000) :xyz"),
    },
    Case {
        name: "printf-2.3.7.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 10 10 (-5.4300000000e-03) :xyz"),
    },
    Case {
        name: "printf-2.3.7.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 10 10 (  -0.00543) :xyz"),
    },
    Case {
        name: "printf-2.3.8.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 10, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.8.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.0000000000e+00) :xyz"),
    },
    Case {
        name: "printf-2.3.8.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0xbff0000000000000),
        expect: Expect::Exact("abc: (        -1) :xyz"),
    },
    Case {
        name: "printf-2.3.8.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0xbff0000000000000),
        expect: Expect::Exact("abc: 10 10 (-1) :xyz"),
    },
    Case {
        name: "printf-2.3.8.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0xbff0000000000000),
        expect: Expect::Exact("abc: 10 10 (-1.00000) :xyz"),
    },
    Case {
        name: "printf-2.3.8.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0xbff0000000000000),
        expect: Expect::Exact("abc: 10 10 (-000000001) :xyz"),
    },
    Case {
        name: "printf-2.3.8.7",
        call: Call::Double(b"abc: %d %d (%10.10f) :xyz", 10, 10, 0xbff0000000000000),
        expect: Expect::Exact("abc: 10 10 (-1.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.8.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0xbff0000000000000),
        expect: Expect::Exact("abc: 10 10 (-1.0000000000e+00) :xyz"),
    },
    Case {
        name: "printf-2.3.8.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0xbff0000000000000),
        expect: Expect::Exact("abc: 10 10 (        -1) :xyz"),
    },
    Case {
        name: "printf-2.3.9.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 10, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-99.9999900000) :xyz"),
    },
    Case {
        name: "printf-2.3.9.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-9.9999990000e+01) :xyz"),
    },
    Case {
        name: "printf-2.3.9.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: ( -99.99999) :xyz"),
    },
    Case {
        name: "printf-2.3.9.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 10 10 (-100) :xyz"),
    },
    Case {
        name: "printf-2.3.9.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 10 10 (-100.000) :xyz"),
    },
    Case {
        name: "printf-2.3.9.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 10 10 (-000000100) :xyz"),
    },
    Case {
        name: "printf-2.3.9.7",
        call: Call::Double(b"abc: %d %d (%10.10f) :xyz", 10, 10, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 10 10 (-99.9999900000) :xyz"),
    },
    Case {
        name: "printf-2.3.9.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 10 10 (-9.9999990000e+01) :xyz"),
    },
    Case {
        name: "printf-2.3.9.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 10 10 ( -99.99999) :xyz"),
    },
    Case {
        name: "printf-2.3.10.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 10, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3140000000.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.10.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.1400000000e+09) :xyz"),
    },
    Case {
        name: "printf-2.3.10.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3140000000) :xyz"),
    },
    Case {
        name: "printf-2.3.10.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0x41e7651320000000),
        expect: Expect::Exact("abc: 10 10 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.3.10.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0x41e7651320000000),
        expect: Expect::Exact("abc: 10 10 (3.14000e+09) :xyz"),
    },
    Case {
        name: "printf-2.3.10.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0x41e7651320000000),
        expect: Expect::Exact("abc: 10 10 (003.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.3.10.7",
        call: Call::Double(b"abc: %d %d (%10.10f) :xyz", 10, 10, 0x41e7651320000000),
        expect: Expect::Exact("abc: 10 10 (3140000000.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.10.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0x41e7651320000000),
        expect: Expect::Exact("abc: 10 10 (3.1400000000e+09) :xyz"),
    },
    Case {
        name: "printf-2.3.10.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0x41e7651320000000),
        expect: Expect::Exact("abc: 10 10 (3140000000) :xyz"),
    },
    Case {
        name: "printf-2.3.11.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.7273200000e+88) :xyz"),
    },
    Case {
        name: "printf-2.3.11.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.3.11.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 10 10 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.3.11.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 10 10 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.3.11.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 10 10 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.3.11.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 10 10 (-4.7273200000e+88) :xyz"),
    },
    Case {
        name: "printf-2.3.11.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 10 10 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.3.12.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.8799100000e+143) :xyz"),
    },
    Case {
        name: "printf-2.3.12.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.3.12.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 10 10 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.3.12.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 10 10 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.3.12.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 10 10 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.3.12.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 10 10 (9.8799100000e+143) :xyz"),
    },
    Case {
        name: "printf-2.3.12.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 10 10 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.3.13.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 10, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-0.0000000063) :xyz"),
    },
    Case {
        name: "printf-2.3.13.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.2872910000e-09) :xyz"),
    },
    Case {
        name: "printf-2.3.13.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.287291e-09) :xyz"),
    },
    Case {
        name: "printf-2.3.13.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 10 10 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.3.13.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 10 10 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.3.13.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 10 10 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.3.13.7",
        call: Call::Double(b"abc: %d %d (%10.10f) :xyz", 10, 10, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 10 10 (-0.0000000063) :xyz"),
    },
    Case {
        name: "printf-2.3.13.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 10 10 (-6.2872910000e-09) :xyz"),
    },
    Case {
        name: "printf-2.3.13.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 10 10 (-6.287291e-09) :xyz"),
    },
    Case {
        name: "printf-2.3.14.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 10, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (0.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.14.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 10, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.3882639200e-110) :xyz"),
    },
    Case {
        name: "printf-2.3.14.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 10, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.38826392e-110) :xyz"),
    },
    Case {
        name: "printf-2.3.14.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 10, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 10 10 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.3.14.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 10, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 10 10 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.3.14.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 10, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 10 10 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.3.14.7",
        call: Call::Double(b"abc: %d %d (%10.10f) :xyz", 10, 10, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 10 10 (0.0000000000) :xyz"),
    },
    Case {
        name: "printf-2.3.14.8",
        call: Call::Double(b"abc: %d %d (%10.10e) :xyz", 10, 10, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 10 10 (3.3882639200e-110) :xyz"),
    },
    Case {
        name: "printf-2.3.14.9",
        call: Call::Double(b"abc: %d %d (%10.10g) :xyz", 10, 10, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 10 10 (3.38826392e-110) :xyz"),
    },
    Case {
        name: "printf-2.4.1.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (   0.00100) :xyz"),
    },
    Case {
        name: "printf-2.4.1.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (1.00000e-03) :xyz"),
    },
    Case {
        name: "printf-2.4.1.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (     0.001) :xyz"),
    },
    Case {
        name: "printf-2.4.1.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 10 5 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.4.1.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 10 5 (0.00100000) :xyz"),
    },
    Case {
        name: "printf-2.4.1.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 10 5 (000000.001) :xyz"),
    },
    Case {
        name: "printf-2.4.1.7",
        call: Call::Double(b"abc: %d %d (%10.5f) :xyz", 10, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 10 5 (   0.00100) :xyz"),
    },
    Case {
        name: "printf-2.4.1.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 10 5 (1.00000e-03) :xyz"),
    },
    Case {
        name: "printf-2.4.1.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 10 5 (     0.001) :xyz"),
    },
    Case {
        name: "printf-2.4.2.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (   0.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.2.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1.00000e-20) :xyz"),
    },
    Case {
        name: "printf-2.4.2.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (     1e-20) :xyz"),
    },
    Case {
        name: "printf-2.4.2.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 10 5 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.4.2.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 10 5 (1.00000e-20) :xyz"),
    },
    Case {
        name: "printf-2.4.2.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 10 5 (000001e-20) :xyz"),
    },
    Case {
        name: "printf-2.4.2.7",
        call: Call::Double(b"abc: %d %d (%10.5f) :xyz", 10, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 10 5 (   0.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.2.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 10 5 (1.00000e-20) :xyz"),
    },
    Case {
        name: "printf-2.4.2.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 10 5 (     1e-20) :xyz"),
    },
    Case {
        name: "printf-2.4.3.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (   1.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.3.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.00000e+00) :xyz"),
    },
    Case {
        name: "printf-2.4.3.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (         1) :xyz"),
    },
    Case {
        name: "printf-2.4.3.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 10 5 (1) :xyz"),
    },
    Case {
        name: "printf-2.4.3.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 10 5 (1.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.3.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 10 5 (0000000001) :xyz"),
    },
    Case {
        name: "printf-2.4.3.7",
        call: Call::Double(b"abc: %d %d (%10.5f) :xyz", 10, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 10 5 (   1.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.3.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 10 5 (1.00000e+00) :xyz"),
    },
    Case {
        name: "printf-2.4.3.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 10 5 (         1) :xyz"),
    },
    Case {
        name: "printf-2.4.4.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: (   0.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.4.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.00000e+00) :xyz"),
    },
    Case {
        name: "printf-2.4.4.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: (         0) :xyz"),
    },
    Case {
        name: "printf-2.4.4.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: 10 5 (0) :xyz"),
    },
    Case {
        name: "printf-2.4.4.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: 10 5 (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.4.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: 10 5 (0000000000) :xyz"),
    },
    Case {
        name: "printf-2.4.4.7",
        call: Call::Double(b"abc: %d %d (%10.5f) :xyz", 10, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: 10 5 (   0.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.4.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: 10 5 (0.00000e+00) :xyz"),
    },
    Case {
        name: "printf-2.4.4.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0x0000000000000000),
        expect: Expect::Exact("abc: 10 5 (         0) :xyz"),
    },
    Case {
        name: "printf-2.4.5.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: ( 100.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.5.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: (1.00000e+02) :xyz"),
    },
    Case {
        name: "printf-2.4.5.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: (       100) :xyz"),
    },
    Case {
        name: "printf-2.4.5.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: 10 5 (100) :xyz"),
    },
    Case {
        name: "printf-2.4.5.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: 10 5 (100.000) :xyz"),
    },
    Case {
        name: "printf-2.4.5.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: 10 5 (0000000100) :xyz"),
    },
    Case {
        name: "printf-2.4.5.7",
        call: Call::Double(b"abc: %d %d (%10.5f) :xyz", 10, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: 10 5 ( 100.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.5.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: 10 5 (1.00000e+02) :xyz"),
    },
    Case {
        name: "printf-2.4.5.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0x4059000000000000),
        expect: Expect::Exact("abc: 10 5 (       100) :xyz"),
    },
    Case {
        name: "printf-2.4.6.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (   9.99999) :xyz"),
    },
    Case {
        name: "printf-2.4.6.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (9.99999e+00) :xyz"),
    },
    Case {
        name: "printf-2.4.6.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (        10) :xyz"),
    },
    Case {
        name: "printf-2.4.6.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 10 5 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.4.6.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 10 5 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.4.6.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 10 5 (0009.99999) :xyz"),
    },
    Case {
        name: "printf-2.4.6.7",
        call: Call::Double(b"abc: %d %d (%10.5f) :xyz", 10, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 10 5 (   9.99999) :xyz"),
    },
    Case {
        name: "printf-2.4.6.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 10 5 (9.99999e+00) :xyz"),
    },
    Case {
        name: "printf-2.4.6.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 10 5 (        10) :xyz"),
    },
    Case {
        name: "printf-2.4.7.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (  -0.00543) :xyz"),
    },
    Case {
        name: "printf-2.4.7.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-5.43000e-03) :xyz"),
    },
    Case {
        name: "printf-2.4.7.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (  -0.00543) :xyz"),
    },
    Case {
        name: "printf-2.4.7.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 10 5 (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.4.7.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 10 5 (-0.00543000) :xyz"),
    },
    Case {
        name: "printf-2.4.7.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 10 5 (-000.00543) :xyz"),
    },
    Case {
        name: "printf-2.4.7.7",
        call: Call::Double(b"abc: %d %d (%10.5f) :xyz", 10, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 10 5 (  -0.00543) :xyz"),
    },
    Case {
        name: "printf-2.4.7.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 10 5 (-5.43000e-03) :xyz"),
    },
    Case {
        name: "printf-2.4.7.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 10 5 (  -0.00543) :xyz"),
    },
    Case {
        name: "printf-2.4.8.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: (  -1.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.8.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.00000e+00) :xyz"),
    },
    Case {
        name: "printf-2.4.8.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: (        -1) :xyz"),
    },
    Case {
        name: "printf-2.4.8.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: 10 5 (-1) :xyz"),
    },
    Case {
        name: "printf-2.4.8.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: 10 5 (-1.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.8.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: 10 5 (-000000001) :xyz"),
    },
    Case {
        name: "printf-2.4.8.7",
        call: Call::Double(b"abc: %d %d (%10.5f) :xyz", 10, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: 10 5 (  -1.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.8.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: 10 5 (-1.00000e+00) :xyz"),
    },
    Case {
        name: "printf-2.4.8.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0xbff0000000000000),
        expect: Expect::Exact("abc: 10 5 (        -1) :xyz"),
    },
    Case {
        name: "printf-2.4.9.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: ( -99.99999) :xyz"),
    },
    Case {
        name: "printf-2.4.9.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-1.00000e+02) :xyz"),
    },
    Case {
        name: "printf-2.4.9.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (      -100) :xyz"),
    },
    Case {
        name: "printf-2.4.9.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 10 5 (-100) :xyz"),
    },
    Case {
        name: "printf-2.4.9.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 10 5 (-100.000) :xyz"),
    },
    Case {
        name: "printf-2.4.9.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 10 5 (-000000100) :xyz"),
    },
    Case {
        name: "printf-2.4.9.7",
        call: Call::Double(b"abc: %d %d (%10.5f) :xyz", 10, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 10 5 ( -99.99999) :xyz"),
    },
    Case {
        name: "printf-2.4.9.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 10 5 (-1.00000e+02) :xyz"),
    },
    Case {
        name: "printf-2.4.9.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 10 5 (      -100) :xyz"),
    },
    Case {
        name: "printf-2.4.10.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3140000000.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.10.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.14000e+09) :xyz"),
    },
    Case {
        name: "printf-2.4.10.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: (  3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.4.10.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: 10 5 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.4.10.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: 10 5 (3.14000e+09) :xyz"),
    },
    Case {
        name: "printf-2.4.10.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: 10 5 (003.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.4.10.7",
        call: Call::Double(b"abc: %d %d (%10.5f) :xyz", 10, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: 10 5 (3140000000.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.10.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: 10 5 (3.14000e+09) :xyz"),
    },
    Case {
        name: "printf-2.4.10.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0x41e7651320000000),
        expect: Expect::Exact("abc: 10 5 (  3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.4.11.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.4.11.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.7273e+88) :xyz"),
    },
    Case {
        name: "printf-2.4.11.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 10 5 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.4.11.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 10 5 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.4.11.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 10 5 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.4.11.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 10 5 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.4.11.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 10 5 (-4.7273e+88) :xyz"),
    },
    Case {
        name: "printf-2.4.12.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.4.12.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.8799e+143) :xyz"),
    },
    Case {
        name: "printf-2.4.12.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 10 5 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.4.12.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 10 5 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.4.12.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 10 5 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.4.12.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 10 5 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.4.12.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 10 5 (9.8799e+143) :xyz"),
    },
    Case {
        name: "printf-2.4.13.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (  -0.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.13.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.4.13.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.2873e-09) :xyz"),
    },
    Case {
        name: "printf-2.4.13.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 10 5 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.4.13.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 10 5 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.4.13.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 10 5 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.4.13.7",
        call: Call::Double(b"abc: %d %d (%10.5f) :xyz", 10, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 10 5 (  -0.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.13.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 10 5 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.4.13.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 10 5 (-6.2873e-09) :xyz"),
    },
    Case {
        name: "printf-2.4.14.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 10, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (   0.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.14.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 10, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.4.14.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 10, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.3883e-110) :xyz"),
    },
    Case {
        name: "printf-2.4.14.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 10, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 10 5 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.4.14.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 10, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 10 5 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.4.14.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 10, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 10 5 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.4.14.7",
        call: Call::Double(b"abc: %d %d (%10.5f) :xyz", 10, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 10 5 (   0.00000) :xyz"),
    },
    Case {
        name: "printf-2.4.14.8",
        call: Call::Double(b"abc: %d %d (%10.5e) :xyz", 10, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 10 5 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.4.14.9",
        call: Call::Double(b"abc: %d %d (%10.5g) :xyz", 10, 5, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 10 5 (3.3883e-110) :xyz"),
    },
    Case {
        name: "printf-2.5.1.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.00) :xyz"),
    },
    Case {
        name: "printf-2.5.1.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (1.00e-03) :xyz"),
    },
    Case {
        name: "printf-2.5.1.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.001) :xyz"),
    },
    Case {
        name: "printf-2.5.1.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 2 2 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.5.1.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 2 2 (0.00100000) :xyz"),
    },
    Case {
        name: "printf-2.5.1.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 2 2 (000000.001) :xyz"),
    },
    Case {
        name: "printf-2.5.1.7",
        call: Call::Double(b"abc: %d %d (%2.2f) :xyz", 2, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 2 2 (0.00) :xyz"),
    },
    Case {
        name: "printf-2.5.1.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 2 2 (1.00e-03) :xyz"),
    },
    Case {
        name: "printf-2.5.1.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 2 2 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.5.2.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (0.00) :xyz"),
    },
    Case {
        name: "printf-2.5.2.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1.00e-20) :xyz"),
    },
    Case {
        name: "printf-2.5.2.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.5.2.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 2 2 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.5.2.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 2 2 (1.00000e-20) :xyz"),
    },
    Case {
        name: "printf-2.5.2.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 2 2 (000001e-20) :xyz"),
    },
    Case {
        name: "printf-2.5.2.7",
        call: Call::Double(b"abc: %d %d (%2.2f) :xyz", 2, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 2 2 (0.00) :xyz"),
    },
    Case {
        name: "printf-2.5.2.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 2 2 (1.00e-20) :xyz"),
    },
    Case {
        name: "printf-2.5.2.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 2 2 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.5.3.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.00) :xyz"),
    },
    Case {
        name: "printf-2.5.3.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.00e+00) :xyz"),
    },
    Case {
        name: "printf-2.5.3.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: ( 1) :xyz"),
    },
    Case {
        name: "printf-2.5.3.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 2 2 (1) :xyz"),
    },
    Case {
        name: "printf-2.5.3.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 2 2 (1.00000) :xyz"),
    },
    Case {
        name: "printf-2.5.3.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 2 2 (0000000001) :xyz"),
    },
    Case {
        name: "printf-2.5.3.7",
        call: Call::Double(b"abc: %d %d (%2.2f) :xyz", 2, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 2 2 (1.00) :xyz"),
    },
    Case {
        name: "printf-2.5.3.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 2 2 (1.00e+00) :xyz"),
    },
    Case {
        name: "printf-2.5.3.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 2 2 ( 1) :xyz"),
    },
    Case {
        name: "printf-2.5.4.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.00) :xyz"),
    },
    Case {
        name: "printf-2.5.4.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.00e+00) :xyz"),
    },
    Case {
        name: "printf-2.5.4.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: ( 0) :xyz"),
    },
    Case {
        name: "printf-2.5.4.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: 2 2 (0) :xyz"),
    },
    Case {
        name: "printf-2.5.4.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: 2 2 (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.5.4.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: 2 2 (0000000000) :xyz"),
    },
    Case {
        name: "printf-2.5.4.7",
        call: Call::Double(b"abc: %d %d (%2.2f) :xyz", 2, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: 2 2 (0.00) :xyz"),
    },
    Case {
        name: "printf-2.5.4.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: 2 2 (0.00e+00) :xyz"),
    },
    Case {
        name: "printf-2.5.4.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: 2 2 ( 0) :xyz"),
    },
    Case {
        name: "printf-2.5.5.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: (100.00) :xyz"),
    },
    Case {
        name: "printf-2.5.5.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: (1.00e+02) :xyz"),
    },
    Case {
        name: "printf-2.5.5.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: (1e+02) :xyz"),
    },
    Case {
        name: "printf-2.5.5.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: 2 2 (100) :xyz"),
    },
    Case {
        name: "printf-2.5.5.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: 2 2 (100.000) :xyz"),
    },
    Case {
        name: "printf-2.5.5.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: 2 2 (0000000100) :xyz"),
    },
    Case {
        name: "printf-2.5.5.7",
        call: Call::Double(b"abc: %d %d (%2.2f) :xyz", 2, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: 2 2 (100.00) :xyz"),
    },
    Case {
        name: "printf-2.5.5.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: 2 2 (1.00e+02) :xyz"),
    },
    Case {
        name: "printf-2.5.5.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: 2 2 (1e+02) :xyz"),
    },
    Case {
        name: "printf-2.5.6.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (10.00) :xyz"),
    },
    Case {
        name: "printf-2.5.6.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (1.00e+01) :xyz"),
    },
    Case {
        name: "printf-2.5.6.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (10) :xyz"),
    },
    Case {
        name: "printf-2.5.6.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 2 2 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.5.6.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 2 2 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.5.6.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 2 2 (0009.99999) :xyz"),
    },
    Case {
        name: "printf-2.5.6.7",
        call: Call::Double(b"abc: %d %d (%2.2f) :xyz", 2, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 2 2 (10.00) :xyz"),
    },
    Case {
        name: "printf-2.5.6.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 2 2 (1.00e+01) :xyz"),
    },
    Case {
        name: "printf-2.5.6.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 2 2 (10) :xyz"),
    },
    Case {
        name: "printf-2.5.7.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.01) :xyz"),
    },
    Case {
        name: "printf-2.5.7.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-5.43e-03) :xyz"),
    },
    Case {
        name: "printf-2.5.7.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.0054) :xyz"),
    },
    Case {
        name: "printf-2.5.7.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 2 2 (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.5.7.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 2 2 (-0.00543000) :xyz"),
    },
    Case {
        name: "printf-2.5.7.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 2 2 (-000.00543) :xyz"),
    },
    Case {
        name: "printf-2.5.7.7",
        call: Call::Double(b"abc: %d %d (%2.2f) :xyz", 2, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 2 2 (-0.01) :xyz"),
    },
    Case {
        name: "printf-2.5.7.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 2 2 (-5.43e-03) :xyz"),
    },
    Case {
        name: "printf-2.5.7.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 2 2 (-0.0054) :xyz"),
    },
    Case {
        name: "printf-2.5.8.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.00) :xyz"),
    },
    Case {
        name: "printf-2.5.8.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.00e+00) :xyz"),
    },
    Case {
        name: "printf-2.5.8.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1) :xyz"),
    },
    Case {
        name: "printf-2.5.8.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: 2 2 (-1) :xyz"),
    },
    Case {
        name: "printf-2.5.8.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: 2 2 (-1.00000) :xyz"),
    },
    Case {
        name: "printf-2.5.8.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: 2 2 (-000000001) :xyz"),
    },
    Case {
        name: "printf-2.5.8.7",
        call: Call::Double(b"abc: %d %d (%2.2f) :xyz", 2, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: 2 2 (-1.00) :xyz"),
    },
    Case {
        name: "printf-2.5.8.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: 2 2 (-1.00e+00) :xyz"),
    },
    Case {
        name: "printf-2.5.8.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: 2 2 (-1) :xyz"),
    },
    Case {
        name: "printf-2.5.9.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-100.00) :xyz"),
    },
    Case {
        name: "printf-2.5.9.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-1.00e+02) :xyz"),
    },
    Case {
        name: "printf-2.5.9.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-1e+02) :xyz"),
    },
    Case {
        name: "printf-2.5.9.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 2 2 (-100) :xyz"),
    },
    Case {
        name: "printf-2.5.9.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 2 2 (-100.000) :xyz"),
    },
    Case {
        name: "printf-2.5.9.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 2 2 (-000000100) :xyz"),
    },
    Case {
        name: "printf-2.5.9.7",
        call: Call::Double(b"abc: %d %d (%2.2f) :xyz", 2, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 2 2 (-100.00) :xyz"),
    },
    Case {
        name: "printf-2.5.9.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 2 2 (-1.00e+02) :xyz"),
    },
    Case {
        name: "printf-2.5.9.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 2 2 (-1e+02) :xyz"),
    },
    Case {
        name: "printf-2.5.10.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3140000000.00) :xyz"),
    },
    Case {
        name: "printf-2.5.10.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.5.10.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.1e+09) :xyz"),
    },
    Case {
        name: "printf-2.5.10.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: 2 2 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.5.10.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: 2 2 (3.14000e+09) :xyz"),
    },
    Case {
        name: "printf-2.5.10.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: 2 2 (003.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.5.10.7",
        call: Call::Double(b"abc: %d %d (%2.2f) :xyz", 2, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: 2 2 (3140000000.00) :xyz"),
    },
    Case {
        name: "printf-2.5.10.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: 2 2 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.5.10.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: 2 2 (3.1e+09) :xyz"),
    },
    Case {
        name: "printf-2.5.11.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.73e+88) :xyz"),
    },
    Case {
        name: "printf-2.5.11.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.7e+88) :xyz"),
    },
    Case {
        name: "printf-2.5.11.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 2 2 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.5.11.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 2 2 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.5.11.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 2 2 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.5.11.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 2 2 (-4.73e+88) :xyz"),
    },
    Case {
        name: "printf-2.5.11.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 2 2 (-4.7e+88) :xyz"),
    },
    Case {
        name: "printf-2.5.12.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.88e+143) :xyz"),
    },
    Case {
        name: "printf-2.5.12.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.9e+143) :xyz"),
    },
    Case {
        name: "printf-2.5.12.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 2 2 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.5.12.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 2 2 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.5.12.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 2 2 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.5.12.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 2 2 (9.88e+143) :xyz"),
    },
    Case {
        name: "printf-2.5.12.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 2 2 (9.9e+143) :xyz"),
    },
    Case {
        name: "printf-2.5.13.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-0.00) :xyz"),
    },
    Case {
        name: "printf-2.5.13.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.29e-09) :xyz"),
    },
    Case {
        name: "printf-2.5.13.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.3e-09) :xyz"),
    },
    Case {
        name: "printf-2.5.13.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 2 2 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.5.13.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 2 2 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.5.13.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 2 2 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.5.13.7",
        call: Call::Double(b"abc: %d %d (%2.2f) :xyz", 2, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 2 2 (-0.00) :xyz"),
    },
    Case {
        name: "printf-2.5.13.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 2 2 (-6.29e-09) :xyz"),
    },
    Case {
        name: "printf-2.5.13.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 2 2 (-6.3e-09) :xyz"),
    },
    Case {
        name: "printf-2.5.14.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (0.00) :xyz"),
    },
    Case {
        name: "printf-2.5.14.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.39e-110) :xyz"),
    },
    Case {
        name: "printf-2.5.14.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.4e-110) :xyz"),
    },
    Case {
        name: "printf-2.5.14.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 2 2 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.5.14.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 2 2 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.5.14.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 2 2 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.5.14.7",
        call: Call::Double(b"abc: %d %d (%2.2f) :xyz", 2, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 2 2 (0.00) :xyz"),
    },
    Case {
        name: "printf-2.5.14.8",
        call: Call::Double(b"abc: %d %d (%2.2e) :xyz", 2, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 2 2 (3.39e-110) :xyz"),
    },
    Case {
        name: "printf-2.5.14.9",
        call: Call::Double(b"abc: %d %d (%2.2g) :xyz", 2, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 2 2 (3.4e-110) :xyz"),
    },
    Case {
        name: "printf-2.6.1.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.001) :xyz"),
    },
    Case {
        name: "printf-2.6.1.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (1.000e-03) :xyz"),
    },
    Case {
        name: "printf-2.6.1.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.001) :xyz"),
    },
    Case {
        name: "printf-2.6.1.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 2 3 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.6.1.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 2 3 (0.00100000) :xyz"),
    },
    Case {
        name: "printf-2.6.1.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 2 3 (000000.001) :xyz"),
    },
    Case {
        name: "printf-2.6.1.7",
        call: Call::Double(b"abc: %d %d (%2.3f) :xyz", 2, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 2 3 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.6.1.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 2 3 (1.000e-03) :xyz"),
    },
    Case {
        name: "printf-2.6.1.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 2 3 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.6.2.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (0.000) :xyz"),
    },
    Case {
        name: "printf-2.6.2.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1.000e-20) :xyz"),
    },
    Case {
        name: "printf-2.6.2.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.6.2.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 2 3 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.6.2.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 2 3 (1.00000e-20) :xyz"),
    },
    Case {
        name: "printf-2.6.2.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 2 3 (000001e-20) :xyz"),
    },
    Case {
        name: "printf-2.6.2.7",
        call: Call::Double(b"abc: %d %d (%2.3f) :xyz", 2, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 2 3 (0.000) :xyz"),
    },
    Case {
        name: "printf-2.6.2.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 2 3 (1.000e-20) :xyz"),
    },
    Case {
        name: "printf-2.6.2.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 2 3 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.6.3.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.000) :xyz"),
    },
    Case {
        name: "printf-2.6.3.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.000e+00) :xyz"),
    },
    Case {
        name: "printf-2.6.3.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: ( 1) :xyz"),
    },
    Case {
        name: "printf-2.6.3.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 2 3 (1) :xyz"),
    },
    Case {
        name: "printf-2.6.3.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 2 3 (1.00000) :xyz"),
    },
    Case {
        name: "printf-2.6.3.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 2 3 (0000000001) :xyz"),
    },
    Case {
        name: "printf-2.6.3.7",
        call: Call::Double(b"abc: %d %d (%2.3f) :xyz", 2, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 2 3 (1.000) :xyz"),
    },
    Case {
        name: "printf-2.6.3.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 2 3 (1.000e+00) :xyz"),
    },
    Case {
        name: "printf-2.6.3.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 2 3 ( 1) :xyz"),
    },
    Case {
        name: "printf-2.6.4.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.000) :xyz"),
    },
    Case {
        name: "printf-2.6.4.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.000e+00) :xyz"),
    },
    Case {
        name: "printf-2.6.4.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: ( 0) :xyz"),
    },
    Case {
        name: "printf-2.6.4.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: 2 3 (0) :xyz"),
    },
    Case {
        name: "printf-2.6.4.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: 2 3 (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.6.4.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: 2 3 (0000000000) :xyz"),
    },
    Case {
        name: "printf-2.6.4.7",
        call: Call::Double(b"abc: %d %d (%2.3f) :xyz", 2, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: 2 3 (0.000) :xyz"),
    },
    Case {
        name: "printf-2.6.4.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: 2 3 (0.000e+00) :xyz"),
    },
    Case {
        name: "printf-2.6.4.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: 2 3 ( 0) :xyz"),
    },
    Case {
        name: "printf-2.6.5.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: (100.000) :xyz"),
    },
    Case {
        name: "printf-2.6.5.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: (1.000e+02) :xyz"),
    },
    Case {
        name: "printf-2.6.5.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: (100) :xyz"),
    },
    Case {
        name: "printf-2.6.5.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: 2 3 (100) :xyz"),
    },
    Case {
        name: "printf-2.6.5.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: 2 3 (100.000) :xyz"),
    },
    Case {
        name: "printf-2.6.5.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: 2 3 (0000000100) :xyz"),
    },
    Case {
        name: "printf-2.6.5.7",
        call: Call::Double(b"abc: %d %d (%2.3f) :xyz", 2, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: 2 3 (100.000) :xyz"),
    },
    Case {
        name: "printf-2.6.5.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: 2 3 (1.000e+02) :xyz"),
    },
    Case {
        name: "printf-2.6.5.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: 2 3 (100) :xyz"),
    },
    Case {
        name: "printf-2.6.6.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (10.000) :xyz"),
    },
    Case {
        name: "printf-2.6.6.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (1.000e+01) :xyz"),
    },
    Case {
        name: "printf-2.6.6.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (10) :xyz"),
    },
    Case {
        name: "printf-2.6.6.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 2 3 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.6.6.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 2 3 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.6.6.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 2 3 (0009.99999) :xyz"),
    },
    Case {
        name: "printf-2.6.6.7",
        call: Call::Double(b"abc: %d %d (%2.3f) :xyz", 2, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 2 3 (10.000) :xyz"),
    },
    Case {
        name: "printf-2.6.6.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 2 3 (1.000e+01) :xyz"),
    },
    Case {
        name: "printf-2.6.6.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 2 3 (10) :xyz"),
    },
    Case {
        name: "printf-2.6.7.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.005) :xyz"),
    },
    Case {
        name: "printf-2.6.7.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-5.430e-03) :xyz"),
    },
    Case {
        name: "printf-2.6.7.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.6.7.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 2 3 (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.6.7.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 2 3 (-0.00543000) :xyz"),
    },
    Case {
        name: "printf-2.6.7.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 2 3 (-000.00543) :xyz"),
    },
    Case {
        name: "printf-2.6.7.7",
        call: Call::Double(b"abc: %d %d (%2.3f) :xyz", 2, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 2 3 (-0.005) :xyz"),
    },
    Case {
        name: "printf-2.6.7.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 2 3 (-5.430e-03) :xyz"),
    },
    Case {
        name: "printf-2.6.7.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 2 3 (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.6.8.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.000) :xyz"),
    },
    Case {
        name: "printf-2.6.8.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.000e+00) :xyz"),
    },
    Case {
        name: "printf-2.6.8.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1) :xyz"),
    },
    Case {
        name: "printf-2.6.8.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: 2 3 (-1) :xyz"),
    },
    Case {
        name: "printf-2.6.8.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: 2 3 (-1.00000) :xyz"),
    },
    Case {
        name: "printf-2.6.8.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: 2 3 (-000000001) :xyz"),
    },
    Case {
        name: "printf-2.6.8.7",
        call: Call::Double(b"abc: %d %d (%2.3f) :xyz", 2, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: 2 3 (-1.000) :xyz"),
    },
    Case {
        name: "printf-2.6.8.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: 2 3 (-1.000e+00) :xyz"),
    },
    Case {
        name: "printf-2.6.8.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: 2 3 (-1) :xyz"),
    },
    Case {
        name: "printf-2.6.9.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-100.000) :xyz"),
    },
    Case {
        name: "printf-2.6.9.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-1.000e+02) :xyz"),
    },
    Case {
        name: "printf-2.6.9.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-100) :xyz"),
    },
    Case {
        name: "printf-2.6.9.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 2 3 (-100) :xyz"),
    },
    Case {
        name: "printf-2.6.9.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 2 3 (-100.000) :xyz"),
    },
    Case {
        name: "printf-2.6.9.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 2 3 (-000000100) :xyz"),
    },
    Case {
        name: "printf-2.6.9.7",
        call: Call::Double(b"abc: %d %d (%2.3f) :xyz", 2, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 2 3 (-100.000) :xyz"),
    },
    Case {
        name: "printf-2.6.9.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 2 3 (-1.000e+02) :xyz"),
    },
    Case {
        name: "printf-2.6.9.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 2 3 (-100) :xyz"),
    },
    Case {
        name: "printf-2.6.10.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3140000000.000) :xyz"),
    },
    Case {
        name: "printf-2.6.10.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.140e+09) :xyz"),
    },
    Case {
        name: "printf-2.6.10.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.6.10.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: 2 3 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.6.10.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: 2 3 (3.14000e+09) :xyz"),
    },
    Case {
        name: "printf-2.6.10.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: 2 3 (003.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.6.10.7",
        call: Call::Double(b"abc: %d %d (%2.3f) :xyz", 2, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: 2 3 (3140000000.000) :xyz"),
    },
    Case {
        name: "printf-2.6.10.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: 2 3 (3.140e+09) :xyz"),
    },
    Case {
        name: "printf-2.6.10.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: 2 3 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.6.11.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.727e+88) :xyz"),
    },
    Case {
        name: "printf-2.6.11.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.73e+88) :xyz"),
    },
    Case {
        name: "printf-2.6.11.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 2 3 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.6.11.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 2 3 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.6.11.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 2 3 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.6.11.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 2 3 (-4.727e+88) :xyz"),
    },
    Case {
        name: "printf-2.6.11.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 2 3 (-4.73e+88) :xyz"),
    },
    Case {
        name: "printf-2.6.12.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.880e+143) :xyz"),
    },
    Case {
        name: "printf-2.6.12.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.88e+143) :xyz"),
    },
    Case {
        name: "printf-2.6.12.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 2 3 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.6.12.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 2 3 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.6.12.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 2 3 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.6.12.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 2 3 (9.880e+143) :xyz"),
    },
    Case {
        name: "printf-2.6.12.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 2 3 (9.88e+143) :xyz"),
    },
    Case {
        name: "printf-2.6.13.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-0.000) :xyz"),
    },
    Case {
        name: "printf-2.6.13.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.287e-09) :xyz"),
    },
    Case {
        name: "printf-2.6.13.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.29e-09) :xyz"),
    },
    Case {
        name: "printf-2.6.13.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 2 3 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.6.13.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 2 3 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.6.13.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 2 3 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.6.13.7",
        call: Call::Double(b"abc: %d %d (%2.3f) :xyz", 2, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 2 3 (-0.000) :xyz"),
    },
    Case {
        name: "printf-2.6.13.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 2 3 (-6.287e-09) :xyz"),
    },
    Case {
        name: "printf-2.6.13.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 2 3 (-6.29e-09) :xyz"),
    },
    Case {
        name: "printf-2.6.14.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 2, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (0.000) :xyz"),
    },
    Case {
        name: "printf-2.6.14.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 2, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.388e-110) :xyz"),
    },
    Case {
        name: "printf-2.6.14.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 2, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.39e-110) :xyz"),
    },
    Case {
        name: "printf-2.6.14.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 2, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 2 3 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.6.14.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 2, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 2 3 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.6.14.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 2, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 2 3 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.6.14.7",
        call: Call::Double(b"abc: %d %d (%2.3f) :xyz", 2, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 2 3 (0.000) :xyz"),
    },
    Case {
        name: "printf-2.6.14.8",
        call: Call::Double(b"abc: %d %d (%2.3e) :xyz", 2, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 2 3 (3.388e-110) :xyz"),
    },
    Case {
        name: "printf-2.6.14.9",
        call: Call::Double(b"abc: %d %d (%2.3g) :xyz", 2, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 2 3 (3.39e-110) :xyz"),
    },
    Case {
        name: "printf-2.7.1.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.001) :xyz"),
    },
    Case {
        name: "printf-2.7.1.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (1.000e-03) :xyz"),
    },
    Case {
        name: "printf-2.7.1.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.001) :xyz"),
    },
    Case {
        name: "printf-2.7.1.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 3 3 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.7.1.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 3 3 (0.00100000) :xyz"),
    },
    Case {
        name: "printf-2.7.1.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 3 3 (000000.001) :xyz"),
    },
    Case {
        name: "printf-2.7.1.7",
        call: Call::Double(b"abc: %d %d (%3.3f) :xyz", 3, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 3 3 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.7.1.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 3 3 (1.000e-03) :xyz"),
    },
    Case {
        name: "printf-2.7.1.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 3 3 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.7.2.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (0.000) :xyz"),
    },
    Case {
        name: "printf-2.7.2.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1.000e-20) :xyz"),
    },
    Case {
        name: "printf-2.7.2.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.7.2.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 3 3 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.7.2.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 3 3 (1.00000e-20) :xyz"),
    },
    Case {
        name: "printf-2.7.2.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 3 3 (000001e-20) :xyz"),
    },
    Case {
        name: "printf-2.7.2.7",
        call: Call::Double(b"abc: %d %d (%3.3f) :xyz", 3, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 3 3 (0.000) :xyz"),
    },
    Case {
        name: "printf-2.7.2.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 3 3 (1.000e-20) :xyz"),
    },
    Case {
        name: "printf-2.7.2.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 3 3 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.7.3.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.000) :xyz"),
    },
    Case {
        name: "printf-2.7.3.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.000e+00) :xyz"),
    },
    Case {
        name: "printf-2.7.3.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (  1) :xyz"),
    },
    Case {
        name: "printf-2.7.3.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 3 3 (1) :xyz"),
    },
    Case {
        name: "printf-2.7.3.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 3 3 (1.00000) :xyz"),
    },
    Case {
        name: "printf-2.7.3.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 3 3 (0000000001) :xyz"),
    },
    Case {
        name: "printf-2.7.3.7",
        call: Call::Double(b"abc: %d %d (%3.3f) :xyz", 3, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 3 3 (1.000) :xyz"),
    },
    Case {
        name: "printf-2.7.3.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 3 3 (1.000e+00) :xyz"),
    },
    Case {
        name: "printf-2.7.3.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 3 3 (  1) :xyz"),
    },
    Case {
        name: "printf-2.7.4.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.000) :xyz"),
    },
    Case {
        name: "printf-2.7.4.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.000e+00) :xyz"),
    },
    Case {
        name: "printf-2.7.4.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: (  0) :xyz"),
    },
    Case {
        name: "printf-2.7.4.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: 3 3 (0) :xyz"),
    },
    Case {
        name: "printf-2.7.4.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: 3 3 (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.7.4.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: 3 3 (0000000000) :xyz"),
    },
    Case {
        name: "printf-2.7.4.7",
        call: Call::Double(b"abc: %d %d (%3.3f) :xyz", 3, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: 3 3 (0.000) :xyz"),
    },
    Case {
        name: "printf-2.7.4.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: 3 3 (0.000e+00) :xyz"),
    },
    Case {
        name: "printf-2.7.4.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0x0000000000000000),
        expect: Expect::Exact("abc: 3 3 (  0) :xyz"),
    },
    Case {
        name: "printf-2.7.5.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: (100.000) :xyz"),
    },
    Case {
        name: "printf-2.7.5.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: (1.000e+02) :xyz"),
    },
    Case {
        name: "printf-2.7.5.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: (100) :xyz"),
    },
    Case {
        name: "printf-2.7.5.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: 3 3 (100) :xyz"),
    },
    Case {
        name: "printf-2.7.5.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: 3 3 (100.000) :xyz"),
    },
    Case {
        name: "printf-2.7.5.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: 3 3 (0000000100) :xyz"),
    },
    Case {
        name: "printf-2.7.5.7",
        call: Call::Double(b"abc: %d %d (%3.3f) :xyz", 3, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: 3 3 (100.000) :xyz"),
    },
    Case {
        name: "printf-2.7.5.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: 3 3 (1.000e+02) :xyz"),
    },
    Case {
        name: "printf-2.7.5.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0x4059000000000000),
        expect: Expect::Exact("abc: 3 3 (100) :xyz"),
    },
    Case {
        name: "printf-2.7.6.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (10.000) :xyz"),
    },
    Case {
        name: "printf-2.7.6.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (1.000e+01) :xyz"),
    },
    Case {
        name: "printf-2.7.6.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: ( 10) :xyz"),
    },
    Case {
        name: "printf-2.7.6.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 3 3 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.7.6.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 3 3 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.7.6.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 3 3 (0009.99999) :xyz"),
    },
    Case {
        name: "printf-2.7.6.7",
        call: Call::Double(b"abc: %d %d (%3.3f) :xyz", 3, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 3 3 (10.000) :xyz"),
    },
    Case {
        name: "printf-2.7.6.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 3 3 (1.000e+01) :xyz"),
    },
    Case {
        name: "printf-2.7.6.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 3 3 ( 10) :xyz"),
    },
    Case {
        name: "printf-2.7.7.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.005) :xyz"),
    },
    Case {
        name: "printf-2.7.7.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-5.430e-03) :xyz"),
    },
    Case {
        name: "printf-2.7.7.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.7.7.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 3 3 (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.7.7.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 3 3 (-0.00543000) :xyz"),
    },
    Case {
        name: "printf-2.7.7.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 3 3 (-000.00543) :xyz"),
    },
    Case {
        name: "printf-2.7.7.7",
        call: Call::Double(b"abc: %d %d (%3.3f) :xyz", 3, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 3 3 (-0.005) :xyz"),
    },
    Case {
        name: "printf-2.7.7.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 3 3 (-5.430e-03) :xyz"),
    },
    Case {
        name: "printf-2.7.7.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 3 3 (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.7.8.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.000) :xyz"),
    },
    Case {
        name: "printf-2.7.8.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.000e+00) :xyz"),
    },
    Case {
        name: "printf-2.7.8.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: ( -1) :xyz"),
    },
    Case {
        name: "printf-2.7.8.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: 3 3 (-1) :xyz"),
    },
    Case {
        name: "printf-2.7.8.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: 3 3 (-1.00000) :xyz"),
    },
    Case {
        name: "printf-2.7.8.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: 3 3 (-000000001) :xyz"),
    },
    Case {
        name: "printf-2.7.8.7",
        call: Call::Double(b"abc: %d %d (%3.3f) :xyz", 3, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: 3 3 (-1.000) :xyz"),
    },
    Case {
        name: "printf-2.7.8.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: 3 3 (-1.000e+00) :xyz"),
    },
    Case {
        name: "printf-2.7.8.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0xbff0000000000000),
        expect: Expect::Exact("abc: 3 3 ( -1) :xyz"),
    },
    Case {
        name: "printf-2.7.9.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-100.000) :xyz"),
    },
    Case {
        name: "printf-2.7.9.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-1.000e+02) :xyz"),
    },
    Case {
        name: "printf-2.7.9.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-100) :xyz"),
    },
    Case {
        name: "printf-2.7.9.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 3 3 (-100) :xyz"),
    },
    Case {
        name: "printf-2.7.9.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 3 3 (-100.000) :xyz"),
    },
    Case {
        name: "printf-2.7.9.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 3 3 (-000000100) :xyz"),
    },
    Case {
        name: "printf-2.7.9.7",
        call: Call::Double(b"abc: %d %d (%3.3f) :xyz", 3, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 3 3 (-100.000) :xyz"),
    },
    Case {
        name: "printf-2.7.9.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 3 3 (-1.000e+02) :xyz"),
    },
    Case {
        name: "printf-2.7.9.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 3 3 (-100) :xyz"),
    },
    Case {
        name: "printf-2.7.10.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3140000000.000) :xyz"),
    },
    Case {
        name: "printf-2.7.10.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.140e+09) :xyz"),
    },
    Case {
        name: "printf-2.7.10.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.7.10.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: 3 3 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.7.10.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: 3 3 (3.14000e+09) :xyz"),
    },
    Case {
        name: "printf-2.7.10.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: 3 3 (003.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.7.10.7",
        call: Call::Double(b"abc: %d %d (%3.3f) :xyz", 3, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: 3 3 (3140000000.000) :xyz"),
    },
    Case {
        name: "printf-2.7.10.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: 3 3 (3.140e+09) :xyz"),
    },
    Case {
        name: "printf-2.7.10.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0x41e7651320000000),
        expect: Expect::Exact("abc: 3 3 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.7.11.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.727e+88) :xyz"),
    },
    Case {
        name: "printf-2.7.11.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.73e+88) :xyz"),
    },
    Case {
        name: "printf-2.7.11.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 3 3 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.7.11.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 3 3 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.7.11.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 3 3 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.7.11.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 3 3 (-4.727e+88) :xyz"),
    },
    Case {
        name: "printf-2.7.11.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 3 3 (-4.73e+88) :xyz"),
    },
    Case {
        name: "printf-2.7.12.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.880e+143) :xyz"),
    },
    Case {
        name: "printf-2.7.12.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.88e+143) :xyz"),
    },
    Case {
        name: "printf-2.7.12.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 3 3 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.7.12.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 3 3 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.7.12.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 3 3 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.7.12.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 3 3 (9.880e+143) :xyz"),
    },
    Case {
        name: "printf-2.7.12.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 3 3 (9.88e+143) :xyz"),
    },
    Case {
        name: "printf-2.7.13.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-0.000) :xyz"),
    },
    Case {
        name: "printf-2.7.13.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.287e-09) :xyz"),
    },
    Case {
        name: "printf-2.7.13.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.29e-09) :xyz"),
    },
    Case {
        name: "printf-2.7.13.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 3 3 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.7.13.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 3 3 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.7.13.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 3 3 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.7.13.7",
        call: Call::Double(b"abc: %d %d (%3.3f) :xyz", 3, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 3 3 (-0.000) :xyz"),
    },
    Case {
        name: "printf-2.7.13.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 3 3 (-6.287e-09) :xyz"),
    },
    Case {
        name: "printf-2.7.13.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 3 3 (-6.29e-09) :xyz"),
    },
    Case {
        name: "printf-2.7.14.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (0.000) :xyz"),
    },
    Case {
        name: "printf-2.7.14.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.388e-110) :xyz"),
    },
    Case {
        name: "printf-2.7.14.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.39e-110) :xyz"),
    },
    Case {
        name: "printf-2.7.14.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 3 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.7.14.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 3 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.7.14.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 3 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.7.14.7",
        call: Call::Double(b"abc: %d %d (%3.3f) :xyz", 3, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 3 (0.000) :xyz"),
    },
    Case {
        name: "printf-2.7.14.8",
        call: Call::Double(b"abc: %d %d (%3.3e) :xyz", 3, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 3 (3.388e-110) :xyz"),
    },
    Case {
        name: "printf-2.7.14.9",
        call: Call::Double(b"abc: %d %d (%3.3g) :xyz", 3, 3, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 3 (3.39e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.1.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.00) :xyz"),
    },
    Case {
        name: "printf-2.8.1.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (1.00e-03) :xyz"),
    },
    Case {
        name: "printf-2.8.1.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: (0.001) :xyz"),
    },
    Case {
        name: "printf-2.8.1.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 3 2 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.8.1.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 3 2 (0.00100000) :xyz"),
    },
    Case {
        name: "printf-2.8.1.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 3 2 (000000.001) :xyz"),
    },
    Case {
        name: "printf-2.8.1.7",
        call: Call::Double(b"abc: %d %d (%3.2f) :xyz", 3, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 3 2 (0.00) :xyz"),
    },
    Case {
        name: "printf-2.8.1.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 3 2 (1.00e-03) :xyz"),
    },
    Case {
        name: "printf-2.8.1.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0x3f50624dd2f1a9fc),
        expect: Expect::Exact("abc: 3 2 (0.001) :xyz"),
    },
    Case {
        name: "printf-2.8.2.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (0.00) :xyz"),
    },
    Case {
        name: "printf-2.8.2.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1.00e-20) :xyz"),
    },
    Case {
        name: "printf-2.8.2.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.8.2.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 3 2 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.8.2.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 3 2 (1.00000e-20) :xyz"),
    },
    Case {
        name: "printf-2.8.2.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 3 2 (000001e-20) :xyz"),
    },
    Case {
        name: "printf-2.8.2.7",
        call: Call::Double(b"abc: %d %d (%3.2f) :xyz", 3, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 3 2 (0.00) :xyz"),
    },
    Case {
        name: "printf-2.8.2.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 3 2 (1.00e-20) :xyz"),
    },
    Case {
        name: "printf-2.8.2.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0x3bc79ca10c924223),
        expect: Expect::Exact("abc: 3 2 (1e-20) :xyz"),
    },
    Case {
        name: "printf-2.8.3.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.00) :xyz"),
    },
    Case {
        name: "printf-2.8.3.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (1.00e+00) :xyz"),
    },
    Case {
        name: "printf-2.8.3.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: (  1) :xyz"),
    },
    Case {
        name: "printf-2.8.3.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 3 2 (1) :xyz"),
    },
    Case {
        name: "printf-2.8.3.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 3 2 (1.00000) :xyz"),
    },
    Case {
        name: "printf-2.8.3.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 3 2 (0000000001) :xyz"),
    },
    Case {
        name: "printf-2.8.3.7",
        call: Call::Double(b"abc: %d %d (%3.2f) :xyz", 3, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 3 2 (1.00) :xyz"),
    },
    Case {
        name: "printf-2.8.3.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 3 2 (1.00e+00) :xyz"),
    },
    Case {
        name: "printf-2.8.3.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0x3ff0000000000000),
        expect: Expect::Exact("abc: 3 2 (  1) :xyz"),
    },
    Case {
        name: "printf-2.8.4.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.00) :xyz"),
    },
    Case {
        name: "printf-2.8.4.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: (0.00e+00) :xyz"),
    },
    Case {
        name: "printf-2.8.4.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: (  0) :xyz"),
    },
    Case {
        name: "printf-2.8.4.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: 3 2 (0) :xyz"),
    },
    Case {
        name: "printf-2.8.4.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: 3 2 (0.00000) :xyz"),
    },
    Case {
        name: "printf-2.8.4.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: 3 2 (0000000000) :xyz"),
    },
    Case {
        name: "printf-2.8.4.7",
        call: Call::Double(b"abc: %d %d (%3.2f) :xyz", 3, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: 3 2 (0.00) :xyz"),
    },
    Case {
        name: "printf-2.8.4.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: 3 2 (0.00e+00) :xyz"),
    },
    Case {
        name: "printf-2.8.4.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0x0000000000000000),
        expect: Expect::Exact("abc: 3 2 (  0) :xyz"),
    },
    Case {
        name: "printf-2.8.5.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: (100.00) :xyz"),
    },
    Case {
        name: "printf-2.8.5.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: (1.00e+02) :xyz"),
    },
    Case {
        name: "printf-2.8.5.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: (1e+02) :xyz"),
    },
    Case {
        name: "printf-2.8.5.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: 3 2 (100) :xyz"),
    },
    Case {
        name: "printf-2.8.5.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: 3 2 (100.000) :xyz"),
    },
    Case {
        name: "printf-2.8.5.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: 3 2 (0000000100) :xyz"),
    },
    Case {
        name: "printf-2.8.5.7",
        call: Call::Double(b"abc: %d %d (%3.2f) :xyz", 3, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: 3 2 (100.00) :xyz"),
    },
    Case {
        name: "printf-2.8.5.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: 3 2 (1.00e+02) :xyz"),
    },
    Case {
        name: "printf-2.8.5.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0x4059000000000000),
        expect: Expect::Exact("abc: 3 2 (1e+02) :xyz"),
    },
    Case {
        name: "printf-2.8.6.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (10.00) :xyz"),
    },
    Case {
        name: "printf-2.8.6.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: (1.00e+01) :xyz"),
    },
    Case {
        name: "printf-2.8.6.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: ( 10) :xyz"),
    },
    Case {
        name: "printf-2.8.6.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 3 2 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.8.6.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 3 2 (9.99999) :xyz"),
    },
    Case {
        name: "printf-2.8.6.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 3 2 (0009.99999) :xyz"),
    },
    Case {
        name: "printf-2.8.6.7",
        call: Call::Double(b"abc: %d %d (%3.2f) :xyz", 3, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 3 2 (10.00) :xyz"),
    },
    Case {
        name: "printf-2.8.6.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 3 2 (1.00e+01) :xyz"),
    },
    Case {
        name: "printf-2.8.6.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0x4023fffeb074a772),
        expect: Expect::Exact("abc: 3 2 ( 10) :xyz"),
    },
    Case {
        name: "printf-2.8.7.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.01) :xyz"),
    },
    Case {
        name: "printf-2.8.7.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-5.43e-03) :xyz"),
    },
    Case {
        name: "printf-2.8.7.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: (-0.0054) :xyz"),
    },
    Case {
        name: "printf-2.8.7.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 3 2 (-0.00543) :xyz"),
    },
    Case {
        name: "printf-2.8.7.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 3 2 (-0.00543000) :xyz"),
    },
    Case {
        name: "printf-2.8.7.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 3 2 (-000.00543) :xyz"),
    },
    Case {
        name: "printf-2.8.7.7",
        call: Call::Double(b"abc: %d %d (%3.2f) :xyz", 3, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 3 2 (-0.01) :xyz"),
    },
    Case {
        name: "printf-2.8.7.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 3 2 (-5.43e-03) :xyz"),
    },
    Case {
        name: "printf-2.8.7.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0xbf763dc486ad2dcb),
        expect: Expect::Exact("abc: 3 2 (-0.0054) :xyz"),
    },
    Case {
        name: "printf-2.8.8.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.00) :xyz"),
    },
    Case {
        name: "printf-2.8.8.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: (-1.00e+00) :xyz"),
    },
    Case {
        name: "printf-2.8.8.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: ( -1) :xyz"),
    },
    Case {
        name: "printf-2.8.8.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: 3 2 (-1) :xyz"),
    },
    Case {
        name: "printf-2.8.8.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: 3 2 (-1.00000) :xyz"),
    },
    Case {
        name: "printf-2.8.8.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: 3 2 (-000000001) :xyz"),
    },
    Case {
        name: "printf-2.8.8.7",
        call: Call::Double(b"abc: %d %d (%3.2f) :xyz", 3, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: 3 2 (-1.00) :xyz"),
    },
    Case {
        name: "printf-2.8.8.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: 3 2 (-1.00e+00) :xyz"),
    },
    Case {
        name: "printf-2.8.8.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0xbff0000000000000),
        expect: Expect::Exact("abc: 3 2 ( -1) :xyz"),
    },
    Case {
        name: "printf-2.8.9.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-100.00) :xyz"),
    },
    Case {
        name: "printf-2.8.9.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-1.00e+02) :xyz"),
    },
    Case {
        name: "printf-2.8.9.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: (-1e+02) :xyz"),
    },
    Case {
        name: "printf-2.8.9.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 3 2 (-100) :xyz"),
    },
    Case {
        name: "printf-2.8.9.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 3 2 (-100.000) :xyz"),
    },
    Case {
        name: "printf-2.8.9.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 3 2 (-000000100) :xyz"),
    },
    Case {
        name: "printf-2.8.9.7",
        call: Call::Double(b"abc: %d %d (%3.2f) :xyz", 3, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 3 2 (-100.00) :xyz"),
    },
    Case {
        name: "printf-2.8.9.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 3 2 (-1.00e+02) :xyz"),
    },
    Case {
        name: "printf-2.8.9.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0xc058ffffd60e94ee),
        expect: Expect::Exact("abc: 3 2 (-1e+02) :xyz"),
    },
    Case {
        name: "printf-2.8.10.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3140000000.00) :xyz"),
    },
    Case {
        name: "printf-2.8.10.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.8.10.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: (3.1e+09) :xyz"),
    },
    Case {
        name: "printf-2.8.10.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: 3 2 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.8.10.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: 3 2 (3.14000e+09) :xyz"),
    },
    Case {
        name: "printf-2.8.10.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: 3 2 (003.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.8.10.7",
        call: Call::Double(b"abc: %d %d (%3.2f) :xyz", 3, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: 3 2 (3140000000.00) :xyz"),
    },
    Case {
        name: "printf-2.8.10.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: 3 2 (3.14e+09) :xyz"),
    },
    Case {
        name: "printf-2.8.10.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0x41e7651320000000),
        expect: Expect::Exact("abc: 3 2 (3.1e+09) :xyz"),
    },
    Case {
        name: "printf-2.8.11.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.73e+88) :xyz"),
    },
    Case {
        name: "printf-2.8.11.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: (-4.7e+88) :xyz"),
    },
    Case {
        name: "printf-2.8.11.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 3 2 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.8.11.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 3 2 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.8.11.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 3 2 (-4.72732e+88) :xyz"),
    },
    Case {
        name: "printf-2.8.11.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 3 2 (-4.73e+88) :xyz"),
    },
    Case {
        name: "printf-2.8.11.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0xd257c389b972ac34),
        expect: Expect::Exact("abc: 3 2 (-4.7e+88) :xyz"),
    },
    Case {
        name: "printf-2.8.12.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.88e+143) :xyz"),
    },
    Case {
        name: "printf-2.8.12.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: (9.9e+143) :xyz"),
    },
    Case {
        name: "printf-2.8.12.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 3 2 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.8.12.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 3 2 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.8.12.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 3 2 (9.87991e+143) :xyz"),
    },
    Case {
        name: "printf-2.8.12.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 3 2 (9.88e+143) :xyz"),
    },
    Case {
        name: "printf-2.8.12.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0x5dd441503a07962f),
        expect: Expect::Exact("abc: 3 2 (9.9e+143) :xyz"),
    },
    Case {
        name: "printf-2.8.13.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-0.00) :xyz"),
    },
    Case {
        name: "printf-2.8.13.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.29e-09) :xyz"),
    },
    Case {
        name: "printf-2.8.13.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: (-6.3e-09) :xyz"),
    },
    Case {
        name: "printf-2.8.13.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 3 2 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.8.13.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 3 2 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.8.13.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 3 2 (-6.28729e-09) :xyz"),
    },
    Case {
        name: "printf-2.8.13.7",
        call: Call::Double(b"abc: %d %d (%3.2f) :xyz", 3, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 3 2 (-0.00) :xyz"),
    },
    Case {
        name: "printf-2.8.13.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 3 2 (-6.29e-09) :xyz"),
    },
    Case {
        name: "printf-2.8.13.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0xbe3b00f31679eff9),
        expect: Expect::Exact("abc: 3 2 (-6.3e-09) :xyz"),
    },
    Case {
        name: "printf-2.8.14.1",
        call: Call::Double(b"abc: (%*.*f) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (0.00) :xyz"),
    },
    Case {
        name: "printf-2.8.14.2",
        call: Call::Double(b"abc: (%*.*e) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.39e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.14.3",
        call: Call::Double(b"abc: (%*.*g) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: (3.4e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.14.4",
        call: Call::Double(b"abc: %d %d (%g) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 2 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.14.5",
        call: Call::Double(b"abc: %d %d (%#g) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 2 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.14.6",
        call: Call::Double(b"abc: %d %d (%010g) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 2 (3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.14.7",
        call: Call::Double(b"abc: %d %d (%3.2f) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 2 (0.00) :xyz"),
    },
    Case {
        name: "printf-2.8.14.8",
        call: Call::Double(b"abc: %d %d (%3.2e) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 2 (3.39e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.14.9",
        call: Call::Double(b"abc: %d %d (%3.2g) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 2 (3.4e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.15.1",
        call: Call::Double(b"abc: (% *.*f) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: ( 0.00) :xyz"),
    },
    Case {
        name: "printf-2.8.15.2",
        call: Call::Double(b"abc: (% *.*e) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: ( 3.39e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.15.3",
        call: Call::Double(b"abc: (% *.*g) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: ( 3.4e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.15.4",
        call: Call::Double(b"abc: %d %d (% g) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 2 ( 3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.15.5",
        call: Call::Double(b"abc: %d %d (% #g) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 2 ( 3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.15.6",
        call: Call::Double(b"abc: %d %d (%0 10g) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 2 ( 3.38826e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.15.7",
        call: Call::Double(b"abc: %d %d (% 3.2f) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 2 ( 0.00) :xyz"),
    },
    Case {
        name: "printf-2.8.15.8",
        call: Call::Double(b"abc: %d %d (% 3.2e) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 2 ( 3.39e-110) :xyz"),
    },
    Case {
        name: "printf-2.8.15.9",
        call: Call::Double(b"abc: %d %d (% 3.2g) :xyz", 3, 2, 0x29345f03f5af7674),
        expect: Expect::Exact("abc: 3 2 ( 3.4e-110) :xyz"),
    },
    Case {
        name: "printf-2.9.1",
        call: Call::Double(b"abc: %d %d (%5.0g) :xyz", 0, 0, 0x3ff3be76c8b43958),
        expect: Expect::Exact("abc: 0 0 (    1) :xyz"),
    },
    Case {
        name: "printf-2.9.2",
        call: Call::Double(b"abc: %d %d (%+5.0g) :xyz", 0, 0, 0x3ff3be76c8b43958),
        expect: Expect::Exact("abc: 0 0 (   +1) :xyz"),
    },
    Case {
        name: "printf-2.9.3",
        call: Call::Double(b"abc: %d %d (%+-5.0g) :xyz", 0, 0, 0x3ff3be76c8b43958),
        expect: Expect::Exact("abc: 0 0 (+1   ) :xyz"),
    },
    Case {
        name: "printf-2.10.1",
        call: Call::Double(b"abc: %d %d (%-010.5f) :xyz", 0, 0, 0x3ff3be76c8b43958),
        expect: Expect::Exact("abc: 0 0 (1.23400   ) :xyz"),
    },
    Case {
        name: "printf-2.10.2",
        call: Call::Double(b"abc: %d %d (%010.5f) :xyz", 0, 0, 0x3ff3be76c8b43958),
        expect: Expect::Exact("abc: 0 0 (0001.23400) :xyz"),
    },
    Case {
        name: "printf-2.10.3",
        call: Call::Double(b"abc: %d %d (%+010.5f) :xyz", 0, 0, 0x3ff3be76c8b43958),
        expect: Expect::Exact("abc: 0 0 (+001.23400) :xyz"),
    },
    Case {
        name: "printf-3.8",
        call: Call::Str(
            b"%d A String: (%*s)",
            1,
            -2147483648,
            Some(b"This is the string"),
        ),
        expect: Expect::Exact("1 A String: (This is the string)"),
    },
    Case {
        name: "printf-3.9",
        call: Call::Str(
            b"%d A String: (%.*s)",
            1,
            -2147483648,
            Some(b"This is the string"),
        ),
        expect: Expect::Exact("1 A String: (This is the string)"),
    },
    Case {
        name: "snprintf-3.11",
        call: Call::SnStr(2, b"x%d %d %s", 10, 10, Some(b"This is the string")),
        expect: Expect::Exact("x"),
    },
    Case {
        name: "snprintf-3.12",
        call: Call::SnStr(3, b"x%d %d %s", 10, 10, Some(b"This is the string")),
        expect: Expect::Exact("x1"),
    },
    Case {
        name: "snprintf-3.13",
        call: Call::SnStr(4, b"x%d %d %s", 10, 10, Some(b"This is the string")),
        expect: Expect::Exact("x10"),
    },
    Case {
        name: "snprintf-3.14",
        call: Call::SnStr(5, b"x%d %d %s", 10, 10, Some(b"This is the string")),
        expect: Expect::Exact("x10 "),
    },
    Case {
        name: "snprintf-3.15",
        call: Call::SnStr(6, b"x%d %d %s", 10, 10, Some(b"This is the string")),
        expect: Expect::Exact("x10 1"),
    },
    Case {
        name: "snprintf-3.16",
        call: Call::SnStr(7, b"x%d %d %s", 10, 10, Some(b"This is the string")),
        expect: Expect::Exact("x10 10"),
    },
    Case {
        name: "snprintf-3.17",
        call: Call::SnStr(8, b"x%d %d %s", 10, 10, Some(b"This is the string")),
        expect: Expect::Exact("x10 10 "),
    },
    Case {
        name: "snprintf-3.18",
        call: Call::SnStr(9, b"x%d %d %s", 10, 10, Some(b"This is the string")),
        expect: Expect::Exact("x10 10 T"),
    },
    Case {
        name: "snprintf-3.19",
        call: Call::SnStr(100, b"x%d %d %s", 10, 10, Some(b"This is the string")),
        expect: Expect::Exact("x10 10 This is the string"),
    },
    Case {
        name: "printf-4.1",
        call: Call::Str(b"%d %d A quoted string: '%q'", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: 'Hi Y''all'"),
    },
    Case {
        name: "printf-4.2",
        call: Call::Str(b"%d %d A NULL pointer in %%q: '%q'", 1, 2, None),
        expect: Expect::Exact("1 2 A NULL pointer in %q: '(NULL)'"),
    },
    Case {
        name: "printf-4.3",
        call: Call::Str(b"%d %d A quoted string: %Q", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: 'Hi Y''all'"),
    },
    Case {
        name: "printf-4.4",
        call: Call::Str(b"%d %d A NULL pointer in %%Q: %Q", 1, 2, None),
        expect: Expect::Exact("1 2 A NULL pointer in %Q: NULL"),
    },
    Case {
        name: "printf-4.5",
        call: Call::Str(b"%d %d A quoted string: '%.10q'", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: 'Hi Y''all'"),
    },
    Case {
        name: "printf-4.6",
        call: Call::Str(b"%d %d A quoted string: '%.9q'", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: 'Hi Y''all'"),
    },
    Case {
        name: "printf-4.7",
        call: Call::Str(b"%d %d A quoted string: '%.8q'", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: 'Hi Y''all'"),
    },
    Case {
        name: "printf-4.8",
        call: Call::Str(b"%d %d A quoted string: '%.7q'", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: 'Hi Y''al'"),
    },
    Case {
        name: "printf-4.9",
        call: Call::Str(b"%d %d A quoted string: '%.6q'", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: 'Hi Y''a'"),
    },
    Case {
        name: "printf-4.10",
        call: Call::Str(b"%d %d A quoted string: '%.5q'", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: 'Hi Y'''"),
    },
    Case {
        name: "printf-4.11",
        call: Call::Str(b"%d %d A quoted string: '%.4q'", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: 'Hi Y'"),
    },
    Case {
        name: "printf-4.12",
        call: Call::Str(b"%d %d A quoted string: '%.3q'", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: 'Hi '"),
    },
    Case {
        name: "printf-4.13",
        call: Call::Str(b"%d %d A quoted string: '%.2q'", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: 'Hi'"),
    },
    Case {
        name: "printf-4.14",
        call: Call::Str(b"%d %d A quoted string: '%.1q'", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: 'H'"),
    },
    Case {
        name: "printf-4.15",
        call: Call::Str(b"%d %d A quoted string: '%.0q'", 1, 2, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 2 A quoted string: ''"),
    },
    Case {
        name: "printf-4.16",
        call: Call::Str(b"%d A quoted string: '%.*q'", 1, 6, Some(b"Hi Y'all")),
        expect: Expect::Exact("1 A quoted string: 'Hi Y''a'"),
    },
    Case {
        name: "printf-5.2",
        call: Call::Str(b"%d %d (%-10.10s) %", -9, -10, Some(b"HelloHelloHello")),
        expect: Expect::Exact("-9 -10 (HelloHello) %"),
    },
    Case {
        name: "printf-6.1",
        call: Call::ZTest(b",", &[b"one", b"two", b"three", b"four", b"five", b"six"]),
        expect: Expect::Exact(",one,two,three,four,five,six"),
    },
    Case {
        name: "printf-7.1",
        call: Call::Scaled(b"A double: %g", 0x7fac7b1f3cac7433, 0x3ff0000000000000),
        expect: Expect::Exact("A double: 1e+307"),
    },
    Case {
        name: "printf-7.2",
        call: Call::Scaled(b"A double: %g", 0x7fac7b1f3cac7433, 0x4024000000000000),
        expect: Expect::Exact("A double: 1e+308"),
    },
    Case {
        name: "printf-7.3",
        call: Call::Scaled(b"A double: %g", 0x7fac7b1f3cac7433, 0x4059000000000000),
        expect: Expect::Exact("A double: Inf"),
    },
    Case {
        name: "printf-7.4",
        call: Call::Scaled(b"A double: %g", 0xffac7b1f3cac7433, 0x4059000000000000),
        expect: Expect::Exact("A double: -Inf"),
    },
    Case {
        name: "printf-7.5",
        call: Call::Scaled(b"A double: %+g", 0x7fac7b1f3cac7433, 0x4059000000000000),
        expect: Expect::Exact("A double: +Inf"),
    },
    Case {
        name: "printf-8.1",
        call: Call::Int(b"%u %u %u", [2147483647, -2147483648, -1]),
        expect: Expect::Exact("2147483647 2147483648 4294967295"),
    },
    Case {
        name: "printf-8.2",
        call: Call::Long(b"%lu %lu %lu", [2147483647, -2147483648, -1]),
        expect: Expect::Exact("2147483647 2147483648 4294967295"),
    },
    Case {
        name: "printf-8.3",
        call: Call::Int64(b"%llu %llu %llu", [2147483647, 2147483648, 4294967296]),
        expect: Expect::Exact("2147483647 2147483648 4294967296"),
    },
    Case {
        name: "printf-8.4",
        call: Call::Int64(b"%lld %lld %lld", [2147483647, 2147483648, 4294967296]),
        expect: Expect::Exact("2147483647 2147483648 4294967296"),
    },
    Case {
        name: "printf-8.5",
        call: Call::Int64(b"%llx %llx %llx", [2147483647, 2147483648, 4294967296]),
        expect: Expect::Exact("7fffffff 80000000 100000000"),
    },
    Case {
        name: "printf-8.6",
        call: Call::Int64(b"%llx %llo %lld", [-1, -1, -1]),
        expect: Expect::Exact("ffffffffffffffff 1777777777777777777777 -1"),
    },
    Case {
        name: "printf-8.7",
        call: Call::Int64(b"%llx %llx %llx", [2147483647, 2147483648, 4294967296]),
        expect: Expect::Exact("7fffffff 80000000 100000000"),
    },
    Case {
        name: "printf-9.1",
        call: Call::Int(b"%*.*c", [4, 4, 65]),
        expect: Expect::Exact("AAAA"),
    },
    Case {
        name: "printf-9.2",
        call: Call::Int(b"%*.*c", [-4, 1, 66]),
        expect: Expect::Exact("B   "),
    },
    Case {
        name: "printf-9.3",
        call: Call::Int(b"%*.*c", [4, 1, 67]),
        expect: Expect::Exact("   C"),
    },
    Case {
        name: "printf-9.4",
        call: Call::Int(b"%d %d %c", [4, 1, 67]),
        expect: Expect::Exact("4 1 C"),
    },
    Case {
        name: "printf-9.6",
        call: Call::Int(b"hi%12345.12346yhello", [0, 0, 0]),
        expect: Expect::Exact("hi"),
    },
    Case {
        name: "printf-10.1",
        call: Call::StrOnly(b"%s", b""),
        expect: Expect::Exact(""),
    },
    Case {
        name: "printf-10.2",
        call: Call::StrOnly(b"%q", b""),
        expect: Expect::Exact(""),
    },
    Case {
        name: "printf-10.3",
        call: Call::Double(b"%d %d %f", 1, 1, 0x7e37e43c8800759c),
        expect: Expect::Exact(
            "1 1 1000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000.000000",
        ),
    },
    Case {
        name: "printf-11.1",
        call: Call::Double(b"%d %d %!g", 1, 1, 0x3ff0000000000000),
        expect: Expect::Exact("1 1 1.0"),
    },
    Case {
        name: "printf-11.2",
        call: Call::Double(b"%d %d %!g", 1, 1, 0x405ec00000000000),
        expect: Expect::Exact("1 1 123.0"),
    },
    Case {
        name: "printf-11.3",
        call: Call::Double(b"%d %d %!g", 1, 1, 0x402899999999999a),
        expect: Expect::Exact("1 1 12.3"),
    },
    Case {
        name: "printf-11.4",
        call: Call::Double(b"%d %d %!g", 1, 1, 0x3fbf7ced916872b0),
        expect: Expect::Exact("1 1 0.123"),
    },
    Case {
        name: "printf-11.5",
        call: Call::Double(b"%d %d %!.15g", 1, 1, 0x3ff0000000000000),
        expect: Expect::Exact("1 1 1.0"),
    },
    Case {
        name: "printf-11.6",
        call: Call::Double(b"%d %d %!.15g", 1, 1, 0x4202a05f20000000),
        expect: Expect::Exact("1 1 10000000000.0"),
    },
    Case {
        name: "printf-11.7",
        call: Call::Double(b"%d %d %!.15g", 1, 1, 0x7e37e43c8800759c),
        expect: Expect::Exact("1 1 1.0e+300"),
    },
    Case {
        name: "printf-12.1",
        call: Call::Double(b"%d %d %.2000g", 1, 1, 0x3ff0000000000000),
        expect: Expect::Exact("1 1 1"),
    },
    Case {
        name: "printf-13.1",
        call: Call::HexDouble(b"%.20f", 0x4024000000000000),
        expect: Expect::Exact("10.00000000000000000000"),
    },
    Case {
        name: "printf-13.2",
        call: Call::HexDouble(b"%.20f", 0x4197d78400000000),
        expect: Expect::Exact("100000000.00000000000000000000"),
    },
    Case {
        name: "printf-13.3",
        call: Call::HexDouble(b"%.20f", 0x4693b8b5b5056e17),
        expect: Expect::Exact("100000000000000000000000000000000.00000000000000000000"),
    },
    Case {
        name: "printf-13.4",
        call: Call::HexDouble(b"%.20f", 0x7ff0000000000000),
        expect: Expect::Exact("Inf"),
    },
    Case {
        name: "printf-13.5",
        call: Call::HexDouble(b"%.20f", 0xfff0000000000000),
        expect: Expect::Exact("-Inf"),
    },
    Case {
        name: "printf-13.6",
        call: Call::HexDouble(b"%.20f", 0xfff8000000000000),
        expect: Expect::Exact("NaN"),
    },
    Case {
        name: "printf-13.7",
        call: Call::HexDouble(b"%2147483648.10000f", 0x4693b8b5b5056e17),
        expect: Expect::Like("100000000000000000000000000000000.00"),
    },
    Case {
        name: "printf-14.1",
        call: Call::Str(b"abc-%y-123", 0, 0, Some(b"not used")),
        expect: Expect::Exact("abc-"),
    },
    Case {
        name: "printf-14.3",
        call: Call::Str(b"abc-%T-123", 0, 0, Some(b"not used")),
        expect: Expect::Exact("abc-"),
    },
    Case {
        name: "printf-14.4",
        call: Call::Str(b"abc-%#", 0, 0, Some(b"not used")),
        expect: Expect::Exact("abc-"),
    },
    Case {
        name: "printf-14.5",
        call: Call::Str(b"abc-%*.*s-xyz", 10, -10, Some(b"a_very_long_string")),
        expect: Expect::Exact("abc-a_very_lon-xyz"),
    },
    Case {
        name: "printf-14.6",
        call: Call::Str(b"abc-%5.10/", 0, 0, Some(b"not used")),
        expect: Expect::Exact("abc-"),
    },
    Case {
        name: "printf-14.7",
        call: Call::Str(b"abc-%05.5d", 123, 0, Some(b"not used")),
        expect: Expect::Exact("abc-00123"),
    },
    Case {
        name: "printf-14.8",
        call: Call::Str(b"abc-%05.5d", 1234567, 0, Some(b"not used")),
        expect: Expect::Exact("abc-1234567"),
    },
    Case {
        name: "printf-15.1",
        call: Call::SnInt(5, b"12345", 0),
        expect: Expect::Exact("1234"),
    },
    Case {
        name: "printf-15.2",
        call: Call::SnInt(5, b"", 0),
        expect: Expect::Exact(""),
    },
    Case {
        name: "printf-15.3",
        call: Call::SnInt(0, b"", 0),
        expect: Expect::Exact("abcdefghijklmnopqrstuvwxyz"),
    },
];
