//! The echo virtual-table module of testfixture (`src/test8.c`,
//! `register_echo_module`) on the port, the twin of
//! `tools/tcltest/echo.c`: a virtual table that passes everything to a
//! real table with SQL, and logs its method calls in the TCL list
//! `::echo_module`.  Its uses of the interpreter go over the pipe as
//! "tcl getvar|lappend|cmdexists|call ..." calls back.

use std::sync::Arc;

use sqlite3::connection::Connection;
use sqlite3::error::ErrorCode;
use sqlite3::utf::Encoding;
use sqlite3::vdbe::api::Statement;
use sqlite3::vdbe::exec::Step;
use sqlite3::vdbe::func::{FuncContext, FuncImpl};
use sqlite3::vdbe::mem::{datatype, Mem};
use sqlite3::vtab::{
    constraint_op as op, IndexInfo, Module, VTab, VTabCursor, VtabError, VtabResult,
};

use crate::{call_back_lent, s, Frame};

/// The connection a method runs on, lent to the script (a trace on
/// `::echo_module` may run SQL).
type Lend<'a> = Option<(usize, &'a mut Connection)>;

fn tcl(lend: Lend<'_>, op: &str, args: &[&[u8]]) -> Option<Frame> {
    let mut f = vec![s("tcl"), s(op)];
    f.extend(args.iter().map(|a| a.to_vec()));
    call_back_lent(f, lend, None)
}

/// `Tcl_GetVar`: global variable `name`, if it is set.
fn get_var(lend: Lend<'_>, name: &str) -> Option<Vec<u8>> {
    let r = tcl(lend, "getvar", &[name.as_bytes()])?;
    match (r.first().map(Vec::as_slice), r.get(1)) {
        (Some(b"ret"), Some(v)) if v.first() == Some(&b't') => Some(v[1..].to_vec()),
        _ => None,
    }
}

/// `appendToEchoModule`
fn log(lend: Lend<'_>, z: &[u8]) {
    tcl(lend, "lappend", &[b"echo_module", z]);
}

/// `%Q`
fn quote(z: Option<&[u8]>) -> Vec<u8> {
    let Some(z) = z else {
        return b"NULL".to_vec();
    };
    let mut out = vec![b'\''];
    for &c in z {
        out.push(c);
        if c == b'\'' {
            out.push(b'\'');
        }
    }
    out.push(b'\'');
    out
}

fn cat(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

/// `dequoteString` (which, without a closing quote, leaves the tail of
/// the original after the copied characters, as C's in-place copy does).
fn dequote_string(z: &[u8]) -> Vec<u8> {
    let quote = match z.first() {
        Some(b'\'') => b'\'',
        Some(b'"') => b'"',
        Some(b'`') => b'`',
        Some(b'[') => b']',
        _ => return z.to_vec(),
    };
    let mut w = z.to_vec();
    let mut i = 1;
    let mut j = 0;
    while i < z.len() {
        if z[i] == quote {
            if z.get(i + 1) == Some(&quote) {
                w[j] = quote;
                j += 1;
                i += 1;
            } else {
                w.truncate(j);
                return w;
            }
        } else {
            w[j] = z[i];
            j += 1;
        }
        i += 1;
    }
    w
}

/// `hashString` (of C `char`s, which are signed).
fn hash_string(z: &[u8]) -> i32 {
    let mut val: u32 = 0;
    for &c in z {
        val = (val << 3).wrapping_add(i32::from(c as i8) as u32);
    }
    (val & 0x7fff_ffff) as i32
}

fn prepare(db: &mut Connection, sql: &[u8]) -> Result<Option<Statement>, ErrorCode> {
    db.prepare_legacy(sql).map(|(st, _)| st)
}

/// The modules "echo" and "echo_v2" (the same here: the port calls the
/// savepoint methods of every table, and echo's do nothing).
pub(crate) struct EchoModule {
    pub(crate) h: usize,
}

struct EchoTab {
    h: usize,
    is_pattern: bool,
    in_transaction: bool,
    this: Vec<u8>,
    table_name: Option<Vec<u8>>,
    log_name: Option<Vec<u8>>,
    a_col: Vec<Vec<u8>>,
    a_index: Vec<bool>,
    /// Gone without xDisconnect (destroyed, or never made).
    quiet: bool,
}

impl Drop for EchoTab {
    /// `echoDisconnect`
    fn drop(&mut self) {
        if !self.quiet {
            log(None, b"xDisconnect");
        }
    }
}

impl EchoTab {
    /// `simulateVtabError`
    fn simulate(&self, db: Option<&mut Connection>, method: &str) -> VtabResult<()> {
        let name = format!(
            "echo_module_fail({},{})",
            method,
            String::from_utf8_lossy(self.table_name.as_deref().unwrap_or_default())
        );
        match get_var(db.map(|d| (self.h, d)), &name) {
            Some(e) => Err(VtabError::error(cat(&[b"echo-vtab-error: ", &e]))),
            None => Ok(()),
        }
    }

    /// `echoDeclareVtab`
    fn declare(&mut self, db: &mut Connection) -> ErrorCode {
        let Some(tn) = self.table_name.clone() else {
            return ErrorCode::OK;
        };
        let sql = b"SELECT sql FROM sqlite_schema WHERE type = 'table' AND name = ?";
        let mut st = match prepare(db, sql) {
            Ok(Some(st)) => st,
            Ok(None) => return ErrorCode::MISUSE,
            Err(rc) => return rc,
        };
        st.bind_text(db, 1, &tn);
        let mut rc;
        if matches!(st.step(db), Ok(Step::Row)) {
            let create = st.column_text(db, 0).unwrap_or_default();
            rc = db.declare_vtab(&String::from_utf8_lossy(&create));
            let rc2 = st.finalize(db);
            if rc == ErrorCode::OK {
                rc = rc2;
            }
        } else {
            rc = st.finalize(db);
            if rc == ErrorCode::OK {
                rc = ErrorCode::ERROR;
            }
        }
        if rc == ErrorCode::OK {
            rc = self.get_column_names(db, &tn);
        }
        if rc == ErrorCode::OK {
            rc = self.get_index_array(db, &tn);
        }
        rc
    }

    /// `getColumnNames`
    fn get_column_names(&mut self, db: &mut Connection, tab: &[u8]) -> ErrorCode {
        let sql = cat(&[b"SELECT * FROM ", &quote(Some(tab))]);
        match prepare(db, &sql) {
            Err(rc) => rc,
            Ok(None) => ErrorCode::OK,
            Ok(Some(st)) => {
                let mut rc = ErrorCode::OK;
                for i in 0..st.column_count() {
                    match st.column_name(i) {
                        Some(n) => self.a_col.push(n),
                        None => {
                            rc = ErrorCode::NOMEM;
                            break;
                        }
                    }
                }
                st.finalize(db);
                rc
            }
        }
    }

    /// `getIndexArray`
    fn get_index_array(&mut self, db: &mut Connection, tab: &[u8]) -> ErrorCode {
        let mut a_index = vec![false; self.a_col.len()];
        let sql = cat(&[b"PRAGMA index_list(", tab, b")"]);
        let (mut st, mut rc) = match prepare(db, &sql) {
            Ok(st) => (st, ErrorCode::OK),
            Err(rc) => (None, rc),
        };
        if let Some(s1) = st.as_mut() {
            while matches!(s1.step(db), Ok(Step::Row)) {
                let Some(idx) = s1.column_text(db, 1) else {
                    continue;
                };
                let sql = cat(&[b"PRAGMA index_info(", &idx, b")"]);
                let st2 = match prepare(db, &sql) {
                    Ok(st2) => {
                        rc = ErrorCode::OK;
                        st2
                    }
                    Err(e) => {
                        rc = e;
                        None
                    }
                };
                if let Some(mut s2) = st2 {
                    if matches!(s2.step(db), Ok(Step::Row)) {
                        let cid = s2.column_int(db, 1);
                        if let Some(x) = usize::try_from(cid).ok().and_then(|c| a_index.get_mut(c))
                        {
                            *x = true;
                        }
                    }
                    rc = s2.finalize(db);
                }
                if rc != ErrorCode::OK {
                    break;
                }
            }
        }
        if let Some(s1) = st.take() {
            let rc2 = s1.finalize(db);
            if rc == ErrorCode::OK {
                rc = rc2;
            }
        }
        if rc == ErrorCode::OK {
            self.a_index = a_index;
        }
        rc
    }

    /// `echoTransactionCall`
    fn transaction_call(&self, db: &mut Connection, call: &[u8]) {
        log(Some((self.h, &mut *db)), call);
        let z = cat(&[
            b"echo(",
            self.table_name.as_deref().unwrap_or_default(),
            b")",
        ]);
        log(Some((self.h, db)), &z);
    }

    /// `echoSelectList`
    fn select_list(&self, info: &IndexInfo) -> Option<Vec<u8>> {
        if self.a_col.is_empty() {
            return None;
        }
        let mut z = Vec::new();
        for (i, c) in self.a_col.iter().enumerate() {
            if info.col_used & (1u64 << i.min(63)) != 0 {
                z.extend_from_slice(b", ");
                z.extend_from_slice(c);
            } else {
                z.extend_from_slice(b", NULL");
            }
        }
        Some(z)
    }
}

/// `echoConstructor`
fn construct(h: usize, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<EchoTab> {
    let mut t = EchoTab {
        h,
        is_pattern: false,
        in_transaction: false,
        this: args.get(2).cloned().unwrap_or_default(),
        table_name: None,
        log_name: None,
        a_col: Vec::new(),
        a_index: Vec::new(),
        quiet: true,
    };
    if args.len() > 3 {
        let mut tn = dequote_string(&args[3]);
        if tn.first() == Some(&b'*') {
            tn = cat(&[&args[2], &tn[1..]]);
            t.is_pattern = true;
        }
        t.table_name = Some(tn);
    }
    for a in args {
        log(Some((h, &mut *db)), a);
    }
    let rc = t.declare(db);
    if rc != ErrorCode::OK {
        return Err(VtabError::code(rc));
    }
    t.quiet = false;
    Ok(t)
}

impl Module for EchoModule {
    /// `echoConnect`
    fn connect(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        log(Some((self.h, &mut *db)), b"xConnect");
        Ok(Box::new(construct(self.h, db, args)?))
    }

    /// `echoCreate`
    fn create(&self, db: &mut Connection, args: &[Vec<u8>]) -> VtabResult<Box<dyn VTab>> {
        log(Some((self.h, &mut *db)), b"xCreate");
        let mut t = construct(self.h, db, args)?;
        if args.len() == 5 {
            t.log_name = Some(args[4].clone());
            let sql = cat(&[b"CREATE TABLE ", &quote(Some(&args[4])), b"(logmsg)"]);
            if let Err((rc, _)) = db.exec(&sql, None) {
                t.quiet = true;
                return Err(VtabError::new(rc, db.errmsg()));
            }
        }
        t.in_transaction = true;
        Ok(Box::new(t))
    }
}

impl VTab for EchoTab {
    fn best_index(&mut self, _info: &mut IndexInfo) -> VtabResult<()> {
        Err(VtabError::error(
            "harness: xBestIndex without the connection",
        ))
    }

    /// `echoBestIndex`
    fn best_index_db(&mut self, db: &mut Connection, info: &mut IndexInfo) -> VtabResult<()> {
        let h = self.h;
        let is_ignore_usable = get_var(Some((h, &mut *db)), "echo_module_ignore_usable").is_some();
        self.simulate(Some(&mut *db), "xBestIndex")?;
        let mut n_row = 0;
        let mut cost = None;
        if get_var(Some((h, &mut *db)), "echo_module_cost").is_some() {
            let v = get_var(Some((h, &mut *db)), "echo_module_cost").unwrap_or_default();
            cost = Some(atof(&v));
        } else {
            let sql = cat(&[b"SELECT count(*) FROM ", &quote(self.table_name.as_deref())]);
            let mut st = match prepare(db, &sql) {
                Ok(Some(st)) => st,
                Ok(None) => return Err(VtabError::code(ErrorCode::MISUSE)),
                Err(rc) => return Err(VtabError::code(rc)),
            };
            let _ = st.step(db);
            n_row = st.column_int(db, 0);
            let rc = st.finalize(db);
            if rc != ErrorCode::OK {
                return Err(VtabError::code(rc));
            }
        }
        let col = self
            .select_list(info)
            .ok_or(VtabError::code(ErrorCode::NOMEM))?;
        let mut query = cat(&[
            b"SELECT rowid",
            &col,
            b" FROM ",
            &quote(self.table_name.as_deref()),
        ]);
        let mut sep: &[u8] = b"WHERE";
        let mut n_arg = 0;
        let mut use_idx = false;
        for ii in 0..info.constraints.len() {
            let c = info.constraints[ii];
            if !is_ignore_usable && !c.usable {
                continue;
            }
            let i_col = c.i_column;
            let indexed = usize::try_from(i_col)
                .ok()
                .map_or(true, |i| self.a_index.get(i).copied().unwrap_or(false));
            if !indexed {
                continue;
            }
            let new_col: Vec<u8> = match usize::try_from(i_col) {
                Ok(i) => self.a_col.get(i).cloned().unwrap_or_default(),
                Err(_) => b"rowid".to_vec(),
            };
            use_idx = true;
            let z_op: Option<&[u8]> = match c.op {
                op::EQ => Some(b"="),
                op::LT => Some(b"<"),
                op::GT => Some(b">"),
                op::LE => Some(b"<="),
                op::GE => Some(b">="),
                op::MATCH => Some(b"LIKE"),
                op::LIKE => Some(b"like"),
                op::GLOB => Some(b"glob"),
                op::REGEXP => Some(b"regexp"),
                _ => None,
            };
            if let Some(z_op) = z_op {
                if z_op[0] == b'L' {
                    query.extend_from_slice(&cat(&[
                        b" ",
                        sep,
                        b" ",
                        &new_col,
                        b" LIKE (SELECT '%'||?||'%')",
                    ]));
                } else {
                    query.extend_from_slice(&cat(&[b" ", sep, b" ", &new_col, b" ", z_op, b" ?"]));
                }
                sep = b"AND";
                n_arg += 1;
                info.usage[ii].argv_index = n_arg;
                info.usage[ii].omit = true;
            }
        }
        if info.order_by.len() == 1 {
            let ob = info.order_by[0];
            let ok = usize::try_from(ob.i_column)
                .ok()
                .map_or(true, |i| self.a_index.get(i).copied().unwrap_or(false));
            if ok {
                let new_col: Vec<u8> = match usize::try_from(ob.i_column) {
                    Ok(i) => self.a_col.get(i).cloned().unwrap_or_default(),
                    Err(_) => b"rowid".to_vec(),
                };
                let dir: &[u8] = if ob.desc { b"DESC" } else { b"ASC" };
                query.extend_from_slice(&cat(&[b" ORDER BY ", &new_col, b" ", dir]));
                info.order_by_consumed = true;
            }
        }
        log(Some((h, &mut *db)), b"xBestIndex");
        log(Some((h, &mut *db)), &query);
        info.idx_num = hash_string(&query);
        info.idx_str = Some(query);
        if let Some(c) = cost {
            info.estimated_cost = c;
        } else if use_idx {
            for ii in 0..31 {
                if n_row & (1 << ii) != 0 {
                    info.estimated_cost = f64::from(ii);
                }
            }
        } else {
            info.estimated_cost = f64::from(n_row);
        }
        Ok(())
    }

    /// `echoOpen`
    fn open(&mut self) -> VtabResult<Box<dyn VTabCursor>> {
        self.simulate(None, "xOpen")?;
        Ok(Box::new(EchoCursor {
            stmt: None,
            tab: TabInfo {
                h: self.h,
                table_name: self.table_name.clone(),
            },
        }))
    }

    /// `echoDestroy`
    fn destroy(&mut self, db: &mut Connection) -> VtabResult<()> {
        log(Some((self.h, &mut *db)), b"xDestroy");
        if let Some(l) = self.log_name.clone() {
            let sql = cat(&[b"DROP TABLE ", &quote(Some(&l))]);
            if let Err((rc, _)) = db.exec(&sql, None) {
                return Err(VtabError::code(rc));
            }
        }
        self.quiet = true;
        Ok(())
    }

    fn writable(&self) -> bool {
        true
    }

    /// `echoUpdate`
    fn update(&mut self, db: &mut Connection, args: &mut [Mem]) -> VtabResult<i64> {
        self.simulate(Some(&mut *db), "xUpdate")?;
        let n_data = args.len();
        let t0 = args[0].value_type();
        let tn = quote(self.table_name.as_deref());
        let mut bind_arg_zero = false;
        let mut bind_arg_one = false;
        let mut rc = ErrorCode::OK;
        let z: Vec<u8>;
        if n_data > 1 && t0 == datatype::INTEGER {
            let mut q = cat(&[b"UPDATE ", &tn]);
            let mut sep: &[u8] = b" SET";
            bind_arg_one = args[1].value_type() == datatype::INTEGER;
            bind_arg_zero = true;
            if bind_arg_one {
                q.extend_from_slice(b" SET rowid=?1 ");
                sep = b",";
            }
            for i in 2..n_data {
                let c = self.a_col.get(i - 2).cloned().unwrap_or_default();
                q.extend_from_slice(&cat(&[
                    sep,
                    b" ",
                    &quote(Some(&c)),
                    b"=?",
                    i.to_string().as_bytes(),
                ]));
                sep = b",";
            }
            q.extend_from_slice(format!(" WHERE rowid=?{n_data}").as_bytes());
            z = q;
        } else if n_data == 1 && t0 == datatype::INTEGER {
            z = cat(&[b"DELETE FROM ", &tn, b" WHERE rowid = ?1"]);
            bind_arg_zero = true;
        } else if n_data > 2 && t0 == datatype::NULL {
            let mut ins = cat(&[b"INSERT INTO ", &tn, b" ("]);
            let mut values: Option<Vec<u8>> = None;
            if args[1].value_type() == datatype::INTEGER {
                bind_arg_one = true;
                values = Some(b"?".to_vec());
                ins.extend_from_slice(b"rowid");
            }
            for ii in 2..n_data {
                let c = self.a_col.get(ii - 2).cloned().unwrap_or_default();
                let lead: &[u8] = if values.is_some() { b", " } else { b"" };
                ins.extend_from_slice(&cat(&[lead, &quote(Some(&c))]));
                let mut v = values.take().unwrap_or_default();
                v.extend_from_slice(&cat(&[lead, b"?", ii.to_string().as_bytes()]));
                values = Some(v);
            }
            match values {
                Some(v) => z = cat(&[&ins, b") VALUES(", &v, b")"]),
                None => return Err(VtabError::code(ErrorCode::NOMEM)),
            }
        } else {
            return Err(VtabError::code(ErrorCode::ERROR));
        }
        match prepare(db, &z) {
            Err(e) => rc = e,
            Ok(None) => rc = ErrorCode::MISUSE,
            Ok(Some(mut st)) => {
                if bind_arg_zero {
                    st.bind_value(db, n_data as i32, &args[0]);
                }
                if bind_arg_one {
                    st.bind_value(db, 1, &args[1]);
                }
                for (i, a) in args.iter().enumerate().skip(2) {
                    rc = st.bind_value(db, i as i32, a);
                    if rc != ErrorCode::OK {
                        break;
                    }
                }
                if rc == ErrorCode::OK {
                    let _ = st.step(db);
                    rc = st.finalize(db);
                } else {
                    st.finalize(db);
                }
            }
        }
        if rc != ErrorCode::OK {
            return Err(VtabError::new(
                rc,
                cat(&[b"echo-vtab-error: ", &db.errmsg()]),
            ));
        }
        Ok(db.last_insert_rowid())
    }

    fn transactional(&self) -> bool {
        true
    }

    /// `echoBegin`
    fn begin(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.simulate(Some(&mut *db), "xBegin")?;
        self.transaction_call(db, b"xBegin");
        if get_var(Some((self.h, db)), "echo_module_begin_fail")
            .is_some_and(|v| Some(&v) == self.table_name.as_ref())
        {
            return Err(VtabError::code(ErrorCode::ERROR));
        }
        self.in_transaction = true;
        Ok(())
    }

    /// `echoSync`
    fn sync(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.simulate(Some(&mut *db), "xSync")?;
        self.transaction_call(db, b"xSync");
        if get_var(Some((self.h, db)), "echo_module_sync_fail")
            .is_some_and(|v| Some(&v) == self.table_name.as_ref())
        {
            return Err(VtabError::code(ErrorCode(-1)));
        }
        Ok(())
    }

    /// `echoCommit`
    fn commit(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.simulate(Some(&mut *db), "xCommit")?;
        self.transaction_call(db, b"xCommit");
        self.in_transaction = false;
        Ok(())
    }

    /// `echoRollback`
    fn rollback(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.transaction_call(db, b"xRollback");
        self.in_transaction = false;
        Ok(())
    }

    /// `echoFindFunction`
    fn find_function(&self, _n_arg: i32, name: &[u8]) -> Option<(i32, FuncImpl)> {
        if name != b"glob" {
            return None;
        }
        let r = tcl(None, "cmdexists", &[b"::echo_glob_overload"])?;
        if r.get(1).map(Vec::as_slice) != Some(b"i1") {
            return None;
        }
        let func = |ctx: &mut FuncContext<'_>, args: &mut [Mem]| {
            let mut f = vec![s("tcl"), s("call"), s("::echo_glob_overload")];
            for a in args.iter_mut() {
                f.push(a.value_text(Encoding::Utf8).unwrap_or_default().to_vec());
            }
            match call_back_lent(f, None, None) {
                Some(r) if r.first().map(Vec::as_slice) == Some(b"ret") && r.len() > 1 => {
                    ctx.result_text(&r[1][1..]);
                }
                r => {
                    let m = r.and_then(|r| r.get(1).cloned()).unwrap_or_default();
                    ctx.result_error(&m);
                }
            }
        };
        Some((1, FuncImpl::Scalar(Arc::new(func))))
    }

    fn renamable(&self) -> bool {
        true
    }

    /// `echoRename`
    fn rename(&mut self, db: &mut Connection, new_name: &[u8]) -> VtabResult<()> {
        self.simulate(Some(&mut *db), "xRename")?;
        if self.is_pattern {
            let tn = self.table_name.clone().unwrap_or_default();
            let rest = tn.get(self.this.len()..).unwrap_or_default();
            let sql = cat(&[b"ALTER TABLE ", &tn, b" RENAME TO ", new_name, rest]);
            if let Err((rc, _)) = db.exec(&sql, None) {
                return Err(VtabError::code(rc));
            }
        }
        Ok(())
    }
}

/// What a cursor needs of its table (for `simulateVtabError`).
struct TabInfo {
    h: usize,
    table_name: Option<Vec<u8>>,
}

impl TabInfo {
    fn simulate(&self, db: &mut Connection, method: &str) -> VtabResult<()> {
        let name = format!(
            "echo_module_fail({},{})",
            method,
            String::from_utf8_lossy(self.table_name.as_deref().unwrap_or_default())
        );
        match get_var(Some((self.h, db)), &name) {
            Some(e) => Err(VtabError::error(cat(&[b"echo-vtab-error: ", &e]))),
            None => Ok(()),
        }
    }
}

struct EchoCursor {
    stmt: Option<Statement>,
    tab: TabInfo,
}

impl VTabCursor for EchoCursor {
    /// `echoFilter`
    fn filter(
        &mut self,
        db: &mut Connection,
        _idx_num: i32,
        idx_str: Option<&[u8]>,
        args: &mut [Mem],
    ) -> VtabResult<()> {
        self.tab.simulate(db, "xFilter")?;
        let h = self.tab.h;
        log(Some((h, &mut *db)), b"xFilter");
        log(Some((h, &mut *db)), idx_str.unwrap_or_default());
        for a in args.iter_mut() {
            let t = a.value_text(Encoding::Utf8).map(<[u8]>::to_vec);
            log(Some((h, &mut *db)), &t.unwrap_or_default());
        }
        if let Some(st) = self.stmt.take() {
            st.finalize(db);
        }
        let Some(sql) = idx_str else {
            return Err(VtabError::code(ErrorCode::MISUSE));
        };
        match prepare(db, sql) {
            Err(rc) => return Err(VtabError::code(rc)),
            Ok(st) => self.stmt = st,
        }
        if let Some(st) = self.stmt.as_mut() {
            for (i, a) in args.iter().enumerate() {
                let rc = st.bind_value(db, i as i32 + 1, a);
                if rc != ErrorCode::OK {
                    return Err(VtabError::code(rc));
                }
            }
        }
        self.next(db)
    }

    /// `echoNext`
    fn next(&mut self, db: &mut Connection) -> VtabResult<()> {
        self.tab.simulate(db, "xNext")?;
        if let Some(st) = self.stmt.as_mut() {
            if !matches!(st.step(db), Ok(Step::Row)) {
                let rc = self.stmt.take().map_or(ErrorCode::OK, |st| st.finalize(db));
                if rc != ErrorCode::OK {
                    return Err(VtabError::code(rc));
                }
            }
        }
        Ok(())
    }

    fn eof(&self) -> bool {
        self.stmt.is_none()
    }

    /// `echoColumn`
    fn column(&mut self, db: &mut Connection, ctx: &mut FuncContext<'_>, i: i32) -> VtabResult<()> {
        self.tab.simulate(db, "xColumn")?;
        match self.stmt.as_mut() {
            None => ctx.result_null(),
            Some(st) => {
                let v = st.column_value(db, i + 1);
                ctx.result_value(&v);
            }
        }
        Ok(())
    }

    /// `echoRowid`
    fn rowid(&mut self, db: &mut Connection) -> VtabResult<i64> {
        self.tab.simulate(db, "xRowid")?;
        Ok(self.stmt.as_mut().map_or(0, |st| st.column_int64(db, 0)))
    }

    /// `echoClose`
    fn close(&mut self, db: &mut Connection) {
        if let Some(st) = self.stmt.take() {
            st.finalize(db);
        }
    }
}

/// C's `atof`: the longest leading number.
fn atof(z: &[u8]) -> f64 {
    let t = String::from_utf8_lossy(z);
    let t = t.trim_start();
    let mut end = 0;
    let mut best = 0.0;
    for (i, _) in t.char_indices().chain(std::iter::once((t.len(), ' '))) {
        if let Ok(v) = t[..i].parse::<f64>() {
            best = v;
            end = i;
        }
    }
    let _ = end;
    best
}
