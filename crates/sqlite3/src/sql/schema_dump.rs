//! A text picture of a connection's schemas, for comparing with C's
//! (`tools/golden/schema_golden.c` prints the same lines from C's
//! structures; expressions and SELECTs are printed by the tree viewer).

use crate::connection::Connection;
use crate::util::bstr::{bstr, resolve};

use super::schema::*;
use super::treeview::TreeView;

/// Names are printed byte for byte (a damaged schema can hold any bytes).
fn s(z: &[u8]) -> String {
    bstr(z)
}

fn opt(z: Option<&[u8]>) -> String {
    z.map_or_else(|| "-".to_string(), s)
}

/// Print `line` (with its names put back) and a newline.
fn ln(tv: &mut TreeView, line: String) {
    tv.raw(&resolve(&line));
    tv.raw(b"\n");
}

fn dump_table(tv: &mut TreeView, t: &Table) {
    let aco = match &t.kind {
        TableKind::Ordinary { add_col_offset, .. } => *add_col_offset,
        _ => 0,
    };
    ln(
        tv,
        format!(
            "T {} tnum={} fl={:x} ipk={} ncol={} nnv={} rle={} sz={} kc={} tt={} ref={} aco={}",
            s(&t.name),
            t.tnum,
            t.tab_flags,
            t.i_pkey,
            t.n_col(),
            t.n_nv_col,
            t.n_row_log_est,
            t.sz_tab_row,
            t.key_conf,
            t.e_tab_type(),
            t.n_tab_ref,
            aco
        ),
    );
    let hx: Vec<String> = t.a_hx.iter().map(u8::to_string).collect();
    ln(tv, format!(" X {}", hx.join(" ")));
    for (i, c) in t.cols.iter().enumerate() {
        ln(
            tv,
            format!(
                " C {} {}|{}|{} nn={} ct={} af={} sz={} h={} df={} f={:x}",
                i,
                s(&c.name),
                s(column_type(c, b"-")),
                opt(column_coll(c)),
                c.not_null,
                c.e_ctype,
                c.affinity,
                c.sz_est,
                c.h_name,
                c.i_dflt,
                c.col_flags
            ),
        );
    }
    tv.raw(b" DFLT\n");
    match t.dflt_list() {
        Some(l) => tv.expr_list(Some(l), false, ""),
        None => tv.raw(b"-\n"),
    }
    tv.raw(b" CHECK\n");
    match &t.check {
        Some(l) => tv.expr_list(Some(l), false, ""),
        None => tv.raw(b"-\n"),
    }
    if let TableKind::View { select } = &t.kind {
        tv.raw(b" VIEW\n");
        match select {
            Some(sel) => tv.select(Some(sel), false),
            None => tv.raw(b"-\n"),
        }
    }
    for x in &t.indexes {
        ln(
            tv,
            format!(
                " I {} tab={} tnum={} nk={} nc={} oe={} it={} szr={} u={} unn={} rs={} cov={} \
                 nss={} st1={} nq={} akb={} hv={} he={} cni={:x}",
                s(&x.name),
                s(&x.table),
                x.tnum,
                x.n_key_col,
                x.n_column,
                x.on_error,
                x.idx_type,
                x.sz_idx_row,
                u8::from(x.b_unordered),
                u8::from(x.uniq_not_null),
                u8::from(x.is_resized),
                u8::from(x.is_covering),
                u8::from(x.no_skip_scan),
                u8::from(x.has_stat1),
                u8::from(x.b_no_query),
                u8::from(x.b_asc_key_bug),
                u8::from(x.b_has_vcol),
                u8::from(x.b_has_expr),
                x.col_not_idxed
            ),
        );
        for i in 0..usize::from(x.n_column) {
            ln(
                tv,
                format!(
                    "  c {} {} {}",
                    x.ai_column[i],
                    s(&x.coll[i]),
                    x.sort_order[i]
                ),
            );
        }
        let rle: Vec<String> = x.ai_row_log_est[..=usize::from(x.n_key_col)]
            .iter()
            .map(i16::to_string)
            .collect();
        ln(tv, format!("  rle {}", rle.join(" ")));
        tv.raw(b"  WHERE\n");
        match &x.part_idx_where {
            Some(e) => tv.expr(Some(e), false),
            None => tv.raw(b"-\n"),
        }
        tv.raw(b"  EXPRS\n");
        match &x.col_expr {
            Some(l) => tv.expr_list(Some(l), false, ""),
            None => tv.raw(b"-\n"),
        }
    }
    // Foreign keys newest first, as C lists them.
    for f in t.fkeys().iter().rev() {
        let cols: Vec<String> = f
            .cols
            .iter()
            .map(|(i, z)| format!("{}:{}", i, opt(z.as_deref())))
            .collect();
        ln(
            tv,
            format!(
                " F {} -> {} def={} act={},{} {}",
                s(&f.from),
                s(&f.to),
                f.is_deferred,
                f.actions[0],
                f.actions[1],
                cols.join(" ")
            ),
        );
    }
    let tr: String = t.triggers.iter().map(|z| format!(" {}", s(z))).collect();
    ln(tv, format!(" TR{tr}"));
}

fn dump_trigger(tv: &mut TreeView, key: &[u8], g: &Trigger) {
    ln(
        tv,
        format!(
            "G {} {} tab={} op={} tm={} ret={} db={} tdb={}",
            s(key),
            s(&g.name),
            s(&g.table),
            g.op,
            g.tr_tm,
            u8::from(g.b_returning),
            g.i_db,
            g.i_tab_db
        ),
    );
    tv.raw(b" WHEN\n");
    match &g.when {
        Some(e) => tv.expr(Some(e), false),
        None => tv.raw(b"-\n"),
    }
    tv.raw(b" COLUMNS\n");
    match &g.columns {
        Some(l) => tv.id_list(Some(l), false, ""),
        None => tv.raw(b"-\n"),
    }
    for st in &g.steps {
        ln(
            tv,
            format!(
                " S op={} oc={} span={}",
                st.op,
                st.orconf,
                opt(st.span.as_deref())
            ),
        );
        match &st.src {
            Some(x) => tv.show_src_list(Some(x)),
            None => tv.raw(b"-\n"),
        }
        match &st.where_ {
            Some(x) => tv.expr(Some(x), false),
            None => tv.raw(b"-\n"),
        }
        match &st.expr_list {
            Some(x) => tv.expr_list(Some(x), false, ""),
            None => tv.raw(b"-\n"),
        }
        match &st.id_list {
            Some(x) => tv.id_list(Some(x), false, ""),
            None => tv.raw(b"-\n"),
        }
        match &st.select {
            Some(x) => tv.select(Some(x), false),
            None => tv.raw(b"-\n"),
        }
        match &st.upsert {
            Some(x) => tv.upsert(Some(x), false),
            None => tv.raw(b"-\n"),
        }
    }
}

/// The schema of database `i_db`, as lines of text.
pub fn dump_schema(db: &Connection, i_db: usize) -> Vec<u8> {
    let mut tv = TreeView::new();
    let sch = &db.dbs[i_db].schema;
    ln(&mut tv, format!("D {} {}", i_db, db.dbs[i_db].name));
    for (k, t) in sch.tbl_hash.iter() {
        ln(&mut tv, format!("K {}", s(k)));
        dump_table(&mut tv, t);
    }
    for (k, t) in sch.idx_hash.iter() {
        ln(&mut tv, format!("x {} {}", s(k), s(t)));
    }
    for (k, g) in sch.trig_hash.iter() {
        dump_trigger(&mut tv, k, g);
    }
    for (k, chain) in sch.fkey_hash.iter() {
        let v: Vec<String> = chain
            .iter()
            .map(|(child, pos)| {
                let n = sch.tbl_hash.find(child).map_or(0, |t| t.fkeys().len());
                format!("{}/{}", s(child), n.wrapping_sub(1).wrapping_sub(*pos))
            })
            .collect();
        ln(&mut tv, format!("k {} : {}", s(k), v.join(" ")));
    }
    ln(&mut tv, format!("q {}", opt(sch.seq_tab.as_deref())));
    tv.into_bytes()
}

/// What reading the schemas took from the database files: per database
/// its schema cookie, file format, encoding, cache size and whether it is
/// read, then the connection's encoding and legacy-format flag.
pub fn dump_meta(db: &Connection) -> Vec<u8> {
    let mut out = String::new();
    for (i, d) in db.dbs.iter().enumerate() {
        let cache = if d.cache_size_set { d.cache_size } else { 0 };
        out.push_str(&format!(
            "M {} cookie={} fmt={} enc={} cache={} loaded={}\n",
            i,
            d.schema_cookie,
            d.file_format,
            d.schema.enc,
            cache,
            u8::from(d.schema_loaded)
        ));
    }
    out.push_str(&format!(
        "E enc={} legacy={}\n",
        db.enc as u8,
        u8::from(db.flags & crate::connection::flags::LEGACY_FILE_FMT != 0)
    ));
    out.into_bytes()
}
