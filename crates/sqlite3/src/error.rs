//! Result codes (`SQLITE_OK`, `SQLITE_BUSY`, `SQLITE_IOERR_SHORT_READ`, ...).
//!
//! Generated from `sqlite.h.in` and `sqlite3ErrStr()` in `main.c` of
//! SQLite 3.54.1 by `tools/codegen/gen_errors.py`.  Do not edit.
//!
//! The values are part of the public API (applications compare them, and
//! extended codes are reported to them), so they match C exactly.  An
//! extended code is a primary code in the low byte plus a refinement in the
//! next byte.

use std::fmt;

/// A result code: one of the `SQLITE_*` constants, primary or extended.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ErrorCode(pub i32);

impl ErrorCode {
    /// `SQLITE_OK`
    pub const OK: ErrorCode = ErrorCode(0);
    /// `SQLITE_ERROR`
    pub const ERROR: ErrorCode = ErrorCode(1);
    /// `SQLITE_INTERNAL`
    pub const INTERNAL: ErrorCode = ErrorCode(2);
    /// `SQLITE_PERM`
    pub const PERM: ErrorCode = ErrorCode(3);
    /// `SQLITE_ABORT`
    pub const ABORT: ErrorCode = ErrorCode(4);
    /// `SQLITE_BUSY`
    pub const BUSY: ErrorCode = ErrorCode(5);
    /// `SQLITE_LOCKED`
    pub const LOCKED: ErrorCode = ErrorCode(6);
    /// `SQLITE_NOMEM`
    pub const NOMEM: ErrorCode = ErrorCode(7);
    /// `SQLITE_READONLY`
    pub const READONLY: ErrorCode = ErrorCode(8);
    /// `SQLITE_INTERRUPT`
    pub const INTERRUPT: ErrorCode = ErrorCode(9);
    /// `SQLITE_IOERR`
    pub const IOERR: ErrorCode = ErrorCode(10);
    /// `SQLITE_CORRUPT`
    pub const CORRUPT: ErrorCode = ErrorCode(11);
    /// `SQLITE_NOTFOUND`
    pub const NOTFOUND: ErrorCode = ErrorCode(12);
    /// `SQLITE_FULL`
    pub const FULL: ErrorCode = ErrorCode(13);
    /// `SQLITE_CANTOPEN`
    pub const CANTOPEN: ErrorCode = ErrorCode(14);
    /// `SQLITE_PROTOCOL`
    pub const PROTOCOL: ErrorCode = ErrorCode(15);
    /// `SQLITE_EMPTY`
    pub const EMPTY: ErrorCode = ErrorCode(16);
    /// `SQLITE_SCHEMA`
    pub const SCHEMA: ErrorCode = ErrorCode(17);
    /// `SQLITE_TOOBIG`
    pub const TOOBIG: ErrorCode = ErrorCode(18);
    /// `SQLITE_CONSTRAINT`
    pub const CONSTRAINT: ErrorCode = ErrorCode(19);
    /// `SQLITE_MISMATCH`
    pub const MISMATCH: ErrorCode = ErrorCode(20);
    /// `SQLITE_MISUSE`
    pub const MISUSE: ErrorCode = ErrorCode(21);
    /// `SQLITE_NOLFS`
    pub const NOLFS: ErrorCode = ErrorCode(22);
    /// `SQLITE_AUTH`
    pub const AUTH: ErrorCode = ErrorCode(23);
    /// `SQLITE_FORMAT`
    pub const FORMAT: ErrorCode = ErrorCode(24);
    /// `SQLITE_RANGE`
    pub const RANGE: ErrorCode = ErrorCode(25);
    /// `SQLITE_NOTADB`
    pub const NOTADB: ErrorCode = ErrorCode(26);
    /// `SQLITE_NOTICE`
    pub const NOTICE: ErrorCode = ErrorCode(27);
    /// `SQLITE_WARNING`
    pub const WARNING: ErrorCode = ErrorCode(28);
    /// `SQLITE_ROW`
    pub const ROW: ErrorCode = ErrorCode(100);
    /// `SQLITE_DONE`
    pub const DONE: ErrorCode = ErrorCode(101);
    /// `SQLITE_ERROR_MISSING_COLLSEQ`
    pub const ERROR_MISSING_COLLSEQ: ErrorCode = ErrorCode(257);
    /// `SQLITE_ERROR_RETRY`
    pub const ERROR_RETRY: ErrorCode = ErrorCode(513);
    /// `SQLITE_ERROR_SNAPSHOT`
    pub const ERROR_SNAPSHOT: ErrorCode = ErrorCode(769);
    /// `SQLITE_ERROR_RESERVESIZE`
    pub const ERROR_RESERVESIZE: ErrorCode = ErrorCode(1025);
    /// `SQLITE_ERROR_KEY`
    pub const ERROR_KEY: ErrorCode = ErrorCode(1281);
    /// `SQLITE_ERROR_UNABLE`
    pub const ERROR_UNABLE: ErrorCode = ErrorCode(1537);
    /// `SQLITE_IOERR_READ`
    pub const IOERR_READ: ErrorCode = ErrorCode(266);
    /// `SQLITE_IOERR_SHORT_READ`
    pub const IOERR_SHORT_READ: ErrorCode = ErrorCode(522);
    /// `SQLITE_IOERR_WRITE`
    pub const IOERR_WRITE: ErrorCode = ErrorCode(778);
    /// `SQLITE_IOERR_FSYNC`
    pub const IOERR_FSYNC: ErrorCode = ErrorCode(1034);
    /// `SQLITE_IOERR_DIR_FSYNC`
    pub const IOERR_DIR_FSYNC: ErrorCode = ErrorCode(1290);
    /// `SQLITE_IOERR_TRUNCATE`
    pub const IOERR_TRUNCATE: ErrorCode = ErrorCode(1546);
    /// `SQLITE_IOERR_FSTAT`
    pub const IOERR_FSTAT: ErrorCode = ErrorCode(1802);
    /// `SQLITE_IOERR_UNLOCK`
    pub const IOERR_UNLOCK: ErrorCode = ErrorCode(2058);
    /// `SQLITE_IOERR_RDLOCK`
    pub const IOERR_RDLOCK: ErrorCode = ErrorCode(2314);
    /// `SQLITE_IOERR_DELETE`
    pub const IOERR_DELETE: ErrorCode = ErrorCode(2570);
    /// `SQLITE_IOERR_BLOCKED`
    pub const IOERR_BLOCKED: ErrorCode = ErrorCode(2826);
    /// `SQLITE_IOERR_NOMEM`
    pub const IOERR_NOMEM: ErrorCode = ErrorCode(3082);
    /// `SQLITE_IOERR_ACCESS`
    pub const IOERR_ACCESS: ErrorCode = ErrorCode(3338);
    /// `SQLITE_IOERR_CHECKRESERVEDLOCK`
    pub const IOERR_CHECKRESERVEDLOCK: ErrorCode = ErrorCode(3594);
    /// `SQLITE_IOERR_LOCK`
    pub const IOERR_LOCK: ErrorCode = ErrorCode(3850);
    /// `SQLITE_IOERR_CLOSE`
    pub const IOERR_CLOSE: ErrorCode = ErrorCode(4106);
    /// `SQLITE_IOERR_DIR_CLOSE`
    pub const IOERR_DIR_CLOSE: ErrorCode = ErrorCode(4362);
    /// `SQLITE_IOERR_SHMOPEN`
    pub const IOERR_SHMOPEN: ErrorCode = ErrorCode(4618);
    /// `SQLITE_IOERR_SHMSIZE`
    pub const IOERR_SHMSIZE: ErrorCode = ErrorCode(4874);
    /// `SQLITE_IOERR_SHMLOCK`
    pub const IOERR_SHMLOCK: ErrorCode = ErrorCode(5130);
    /// `SQLITE_IOERR_SHMMAP`
    pub const IOERR_SHMMAP: ErrorCode = ErrorCode(5386);
    /// `SQLITE_IOERR_SEEK`
    pub const IOERR_SEEK: ErrorCode = ErrorCode(5642);
    /// `SQLITE_IOERR_DELETE_NOENT`
    pub const IOERR_DELETE_NOENT: ErrorCode = ErrorCode(5898);
    /// `SQLITE_IOERR_MMAP`
    pub const IOERR_MMAP: ErrorCode = ErrorCode(6154);
    /// `SQLITE_IOERR_GETTEMPPATH`
    pub const IOERR_GETTEMPPATH: ErrorCode = ErrorCode(6410);
    /// `SQLITE_IOERR_CONVPATH`
    pub const IOERR_CONVPATH: ErrorCode = ErrorCode(6666);
    /// `SQLITE_IOERR_VNODE`
    pub const IOERR_VNODE: ErrorCode = ErrorCode(6922);
    /// `SQLITE_IOERR_AUTH`
    pub const IOERR_AUTH: ErrorCode = ErrorCode(7178);
    /// `SQLITE_IOERR_BEGIN_ATOMIC`
    pub const IOERR_BEGIN_ATOMIC: ErrorCode = ErrorCode(7434);
    /// `SQLITE_IOERR_COMMIT_ATOMIC`
    pub const IOERR_COMMIT_ATOMIC: ErrorCode = ErrorCode(7690);
    /// `SQLITE_IOERR_ROLLBACK_ATOMIC`
    pub const IOERR_ROLLBACK_ATOMIC: ErrorCode = ErrorCode(7946);
    /// `SQLITE_IOERR_DATA`
    pub const IOERR_DATA: ErrorCode = ErrorCode(8202);
    /// `SQLITE_IOERR_CORRUPTFS`
    pub const IOERR_CORRUPTFS: ErrorCode = ErrorCode(8458);
    /// `SQLITE_IOERR_IN_PAGE`
    pub const IOERR_IN_PAGE: ErrorCode = ErrorCode(8714);
    /// `SQLITE_IOERR_BADKEY`
    pub const IOERR_BADKEY: ErrorCode = ErrorCode(8970);
    /// `SQLITE_IOERR_CODEC`
    pub const IOERR_CODEC: ErrorCode = ErrorCode(9226);
    /// `SQLITE_LOCKED_SHAREDCACHE`
    pub const LOCKED_SHAREDCACHE: ErrorCode = ErrorCode(262);
    /// `SQLITE_LOCKED_VTAB`
    pub const LOCKED_VTAB: ErrorCode = ErrorCode(518);
    /// `SQLITE_BUSY_RECOVERY`
    pub const BUSY_RECOVERY: ErrorCode = ErrorCode(261);
    /// `SQLITE_BUSY_SNAPSHOT`
    pub const BUSY_SNAPSHOT: ErrorCode = ErrorCode(517);
    /// `SQLITE_BUSY_TIMEOUT`
    pub const BUSY_TIMEOUT: ErrorCode = ErrorCode(773);
    /// `SQLITE_CANTOPEN_NOTEMPDIR`
    pub const CANTOPEN_NOTEMPDIR: ErrorCode = ErrorCode(270);
    /// `SQLITE_CANTOPEN_ISDIR`
    pub const CANTOPEN_ISDIR: ErrorCode = ErrorCode(526);
    /// `SQLITE_CANTOPEN_FULLPATH`
    pub const CANTOPEN_FULLPATH: ErrorCode = ErrorCode(782);
    /// `SQLITE_CANTOPEN_CONVPATH`
    pub const CANTOPEN_CONVPATH: ErrorCode = ErrorCode(1038);
    /// `SQLITE_CANTOPEN_DIRTYWAL`
    pub const CANTOPEN_DIRTYWAL: ErrorCode = ErrorCode(1294);
    /// `SQLITE_CANTOPEN_SYMLINK`
    pub const CANTOPEN_SYMLINK: ErrorCode = ErrorCode(1550);
    /// `SQLITE_CORRUPT_VTAB`
    pub const CORRUPT_VTAB: ErrorCode = ErrorCode(267);
    /// `SQLITE_CORRUPT_SEQUENCE`
    pub const CORRUPT_SEQUENCE: ErrorCode = ErrorCode(523);
    /// `SQLITE_CORRUPT_INDEX`
    pub const CORRUPT_INDEX: ErrorCode = ErrorCode(779);
    /// `SQLITE_READONLY_RECOVERY`
    pub const READONLY_RECOVERY: ErrorCode = ErrorCode(264);
    /// `SQLITE_READONLY_CANTLOCK`
    pub const READONLY_CANTLOCK: ErrorCode = ErrorCode(520);
    /// `SQLITE_READONLY_ROLLBACK`
    pub const READONLY_ROLLBACK: ErrorCode = ErrorCode(776);
    /// `SQLITE_READONLY_DBMOVED`
    pub const READONLY_DBMOVED: ErrorCode = ErrorCode(1032);
    /// `SQLITE_READONLY_CANTINIT`
    pub const READONLY_CANTINIT: ErrorCode = ErrorCode(1288);
    /// `SQLITE_READONLY_DIRECTORY`
    pub const READONLY_DIRECTORY: ErrorCode = ErrorCode(1544);
    /// `SQLITE_ABORT_ROLLBACK`
    pub const ABORT_ROLLBACK: ErrorCode = ErrorCode(516);
    /// `SQLITE_CONSTRAINT_CHECK`
    pub const CONSTRAINT_CHECK: ErrorCode = ErrorCode(275);
    /// `SQLITE_CONSTRAINT_COMMITHOOK`
    pub const CONSTRAINT_COMMITHOOK: ErrorCode = ErrorCode(531);
    /// `SQLITE_CONSTRAINT_FOREIGNKEY`
    pub const CONSTRAINT_FOREIGNKEY: ErrorCode = ErrorCode(787);
    /// `SQLITE_CONSTRAINT_FUNCTION`
    pub const CONSTRAINT_FUNCTION: ErrorCode = ErrorCode(1043);
    /// `SQLITE_CONSTRAINT_NOTNULL`
    pub const CONSTRAINT_NOTNULL: ErrorCode = ErrorCode(1299);
    /// `SQLITE_CONSTRAINT_PRIMARYKEY`
    pub const CONSTRAINT_PRIMARYKEY: ErrorCode = ErrorCode(1555);
    /// `SQLITE_CONSTRAINT_TRIGGER`
    pub const CONSTRAINT_TRIGGER: ErrorCode = ErrorCode(1811);
    /// `SQLITE_CONSTRAINT_UNIQUE`
    pub const CONSTRAINT_UNIQUE: ErrorCode = ErrorCode(2067);
    /// `SQLITE_CONSTRAINT_VTAB`
    pub const CONSTRAINT_VTAB: ErrorCode = ErrorCode(2323);
    /// `SQLITE_CONSTRAINT_ROWID`
    pub const CONSTRAINT_ROWID: ErrorCode = ErrorCode(2579);
    /// `SQLITE_CONSTRAINT_PINNED`
    pub const CONSTRAINT_PINNED: ErrorCode = ErrorCode(2835);
    /// `SQLITE_CONSTRAINT_DATATYPE`
    pub const CONSTRAINT_DATATYPE: ErrorCode = ErrorCode(3091);
    /// `SQLITE_NOTICE_RECOVER_WAL`
    pub const NOTICE_RECOVER_WAL: ErrorCode = ErrorCode(283);
    /// `SQLITE_NOTICE_RECOVER_ROLLBACK`
    pub const NOTICE_RECOVER_ROLLBACK: ErrorCode = ErrorCode(539);
    /// `SQLITE_NOTICE_RBU`
    pub const NOTICE_RBU: ErrorCode = ErrorCode(795);
    /// `SQLITE_WARNING_AUTOINDEX`
    pub const WARNING_AUTOINDEX: ErrorCode = ErrorCode(284);
    /// `SQLITE_AUTH_USER`
    pub const AUTH_USER: ErrorCode = ErrorCode(279);
    /// `SQLITE_OK_LOAD_PERMANENTLY`
    pub const OK_LOAD_PERMANENTLY: ErrorCode = ErrorCode(256);
    /// `SQLITE_OK_SYMLINK`
    pub const OK_SYMLINK: ErrorCode = ErrorCode(512);

    /// The primary code (low 8 bits), e.g. `IOERR` for `IOERR_SHORT_READ`.
    pub fn primary(self) -> ErrorCode {
        ErrorCode(self.0 & 0xff)
    }

    /// True for `SQLITE_OK` (and its extended forms).
    pub fn is_ok(self) -> bool {
        self.primary() == ErrorCode::OK
    }

    /// The constant's name without the `SQLITE_` prefix, or `None` for a
    /// value that is not a defined code.
    pub fn name(self) -> Option<&'static str> {
        Some(match self.0 {
            0 => "OK",
            1 => "ERROR",
            2 => "INTERNAL",
            3 => "PERM",
            4 => "ABORT",
            5 => "BUSY",
            6 => "LOCKED",
            7 => "NOMEM",
            8 => "READONLY",
            9 => "INTERRUPT",
            10 => "IOERR",
            11 => "CORRUPT",
            12 => "NOTFOUND",
            13 => "FULL",
            14 => "CANTOPEN",
            15 => "PROTOCOL",
            16 => "EMPTY",
            17 => "SCHEMA",
            18 => "TOOBIG",
            19 => "CONSTRAINT",
            20 => "MISMATCH",
            21 => "MISUSE",
            22 => "NOLFS",
            23 => "AUTH",
            24 => "FORMAT",
            25 => "RANGE",
            26 => "NOTADB",
            27 => "NOTICE",
            28 => "WARNING",
            100 => "ROW",
            101 => "DONE",
            257 => "ERROR_MISSING_COLLSEQ",
            513 => "ERROR_RETRY",
            769 => "ERROR_SNAPSHOT",
            1025 => "ERROR_RESERVESIZE",
            1281 => "ERROR_KEY",
            1537 => "ERROR_UNABLE",
            266 => "IOERR_READ",
            522 => "IOERR_SHORT_READ",
            778 => "IOERR_WRITE",
            1034 => "IOERR_FSYNC",
            1290 => "IOERR_DIR_FSYNC",
            1546 => "IOERR_TRUNCATE",
            1802 => "IOERR_FSTAT",
            2058 => "IOERR_UNLOCK",
            2314 => "IOERR_RDLOCK",
            2570 => "IOERR_DELETE",
            2826 => "IOERR_BLOCKED",
            3082 => "IOERR_NOMEM",
            3338 => "IOERR_ACCESS",
            3594 => "IOERR_CHECKRESERVEDLOCK",
            3850 => "IOERR_LOCK",
            4106 => "IOERR_CLOSE",
            4362 => "IOERR_DIR_CLOSE",
            4618 => "IOERR_SHMOPEN",
            4874 => "IOERR_SHMSIZE",
            5130 => "IOERR_SHMLOCK",
            5386 => "IOERR_SHMMAP",
            5642 => "IOERR_SEEK",
            5898 => "IOERR_DELETE_NOENT",
            6154 => "IOERR_MMAP",
            6410 => "IOERR_GETTEMPPATH",
            6666 => "IOERR_CONVPATH",
            6922 => "IOERR_VNODE",
            7178 => "IOERR_AUTH",
            7434 => "IOERR_BEGIN_ATOMIC",
            7690 => "IOERR_COMMIT_ATOMIC",
            7946 => "IOERR_ROLLBACK_ATOMIC",
            8202 => "IOERR_DATA",
            8458 => "IOERR_CORRUPTFS",
            8714 => "IOERR_IN_PAGE",
            8970 => "IOERR_BADKEY",
            9226 => "IOERR_CODEC",
            262 => "LOCKED_SHAREDCACHE",
            518 => "LOCKED_VTAB",
            261 => "BUSY_RECOVERY",
            517 => "BUSY_SNAPSHOT",
            773 => "BUSY_TIMEOUT",
            270 => "CANTOPEN_NOTEMPDIR",
            526 => "CANTOPEN_ISDIR",
            782 => "CANTOPEN_FULLPATH",
            1038 => "CANTOPEN_CONVPATH",
            1294 => "CANTOPEN_DIRTYWAL",
            1550 => "CANTOPEN_SYMLINK",
            267 => "CORRUPT_VTAB",
            523 => "CORRUPT_SEQUENCE",
            779 => "CORRUPT_INDEX",
            264 => "READONLY_RECOVERY",
            520 => "READONLY_CANTLOCK",
            776 => "READONLY_ROLLBACK",
            1032 => "READONLY_DBMOVED",
            1288 => "READONLY_CANTINIT",
            1544 => "READONLY_DIRECTORY",
            516 => "ABORT_ROLLBACK",
            275 => "CONSTRAINT_CHECK",
            531 => "CONSTRAINT_COMMITHOOK",
            787 => "CONSTRAINT_FOREIGNKEY",
            1043 => "CONSTRAINT_FUNCTION",
            1299 => "CONSTRAINT_NOTNULL",
            1555 => "CONSTRAINT_PRIMARYKEY",
            1811 => "CONSTRAINT_TRIGGER",
            2067 => "CONSTRAINT_UNIQUE",
            2323 => "CONSTRAINT_VTAB",
            2579 => "CONSTRAINT_ROWID",
            2835 => "CONSTRAINT_PINNED",
            3091 => "CONSTRAINT_DATATYPE",
            283 => "NOTICE_RECOVER_WAL",
            539 => "NOTICE_RECOVER_ROLLBACK",
            795 => "NOTICE_RBU",
            284 => "WARNING_AUTOINDEX",
            279 => "AUTH_USER",
            256 => "OK_LOAD_PERMANENTLY",
            512 => "OK_SYMLINK",
            _ => return None,
        })
    }

    /// `sqlite3_errstr` / `sqlite3ErrStr`: the English description.
    pub fn errstr(self) -> &'static str {
        match self.0 {
            516 => "abort due to ROLLBACK",
            100 => "another row available",
            101 => "no more rows available",
            rc => match rc & 0xff {
                0 => "not an error",
                1 => "SQL logic error",
                3 => "access permission denied",
                4 => "query aborted",
                5 => "database is locked",
                6 => "database table is locked",
                7 => "out of memory",
                8 => "attempt to write a readonly database",
                9 => "interrupted",
                10 => "disk I/O error",
                11 => "database disk image is malformed",
                12 => "unknown operation",
                13 => "database or disk is full",
                14 => "unable to open database file",
                15 => "locking protocol",
                17 => "database schema has changed",
                18 => "string or blob too big",
                19 => "constraint failed",
                20 => "datatype mismatch",
                21 => "bad parameter or other API misuse",
                22 => "large file support is disabled",
                23 => "authorization denied",
                25 => "column index out of range",
                26 => "file is not a database",
                27 => "notification message",
                28 => "warning message",
                _ => "unknown error",
            },
        }
    }
}

impl fmt::Debug for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.name() {
            Some(n) => write!(f, "SQLITE_{n}"),
            None => write!(f, "ErrorCode({})", self.0),
        }
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.errstr())
    }
}

impl std::error::Error for ErrorCode {}

/// A result whose error is a SQLite result code.
pub type Result<T> = std::result::Result<T, ErrorCode>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_and_messages() {
        assert_eq!(ErrorCode::IOERR_SHORT_READ.0, 522);
        assert_eq!(ErrorCode::IOERR_SHORT_READ.primary(), ErrorCode::IOERR);
        assert_eq!(ErrorCode::BUSY.errstr(), "database is locked");
        assert_eq!(ErrorCode::IOERR_SHORT_READ.errstr(), "disk I/O error");
        assert_eq!(ErrorCode::ABORT_ROLLBACK.errstr(), "abort due to ROLLBACK");
        assert_eq!(ErrorCode::INTERNAL.errstr(), "unknown error");
        assert_eq!(
            format!("{:?}", ErrorCode::CANTOPEN_ISDIR),
            "SQLITE_CANTOPEN_ISDIR"
        );
        assert_eq!(ErrorCode(9999).name(), None);
    }
}
