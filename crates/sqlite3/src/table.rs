//! `table.c`: `sqlite3_get_table`, the whole result of some SQL in a
//! table of strings.

use crate::connection::Connection;
use crate::error::ErrorCode;

/// What [`Connection::get_table`] gives: the column names, then each
/// row's values (`None` for NULL), with the numbers of rows and columns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Table {
    /// `azResult` from its first entry: `(n_row + 1) * n_column` values.
    pub values: Vec<Option<Vec<u8>>>,
    /// `*pnRow`
    pub n_row: usize,
    /// `*pnColumn`
    pub n_column: usize,
}

impl Connection {
    /// `sqlite3_get_table`: run `sql` and collect its rows.  On error, the
    /// code and message.
    pub fn get_table(&mut self, sql: &[u8]) -> Result<Table, (ErrorCode, Vec<u8>)> {
        let mut t = Table::default();
        // TabResult.zErrMsg and .rc
        let mut err: Option<(ErrorCode, Vec<u8>)> = None;
        let mut cb = |vals: &[Option<Vec<u8>>], names: &[Vec<u8>]| {
            // sqlite3_get_table_cb (no values: a NULL row, SQLITE_NullCallback)
            let n_col = names.len();
            if t.n_row == 0 {
                t.n_column = n_col;
                t.values.extend(names.iter().map(|n| Some(n.clone())));
            } else if t.n_column != n_col {
                err = Some((
                    ErrorCode::ERROR,
                    b"sqlite3_get_table() called with two or more incompatible queries".to_vec(),
                ));
                return false;
            }
            if !vals.is_empty() {
                t.values.extend(vals.iter().cloned());
                t.n_row += 1;
            }
            true
        };
        let r = self.exec(sql, Some(&mut cb));
        match r {
            Err((rc, _)) if rc.0 & 0xff == ErrorCode::ABORT.0 => {
                let (rc, msg) = err.unwrap_or((ErrorCode::OK, Vec::new()));
                self.err_code = rc;
                Err((rc, msg))
            }
            Err(e) => Err(e),
            Ok(()) => Ok(t),
        }
    }
}
