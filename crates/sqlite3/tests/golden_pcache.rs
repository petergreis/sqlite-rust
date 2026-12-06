//! Compares the page cache (`pcache.rs`) with C's `pcache.c` +
//! `pcache1.c`, step by step.
//!
//! `tools/golden/pcache_golden.c` runs random operation sequences on the
//! real C page cache, the way the pager uses it, and records each
//! operation's result and the full state afterwards: page count, total
//! references, `eCreate`, the synced-page pointer, the dirty list in order,
//! the LRU list in order and the set of resident pages.  This test replays
//! the operations and requires the same results and states.

mod common;
use common::{data_path, Mismatches};
use sqlite3::pcache::{flags, PageCache, PageId, Pgno};

type Cache = PageCache<[u8; 8]>;

fn state(c: &Cache) -> String {
    let join = |v: Vec<Pgno>| {
        v.iter()
            .map(|x| x.to_string())
            .collect::<Vec<_>>()
            .join(",")
    };
    let dirty: Vec<Pgno> = c
        .dirty_list_unsorted()
        .iter()
        .map(|&i| c.page(i).pgno())
        .collect();
    let e = if c.stress_allowed() { 1 } else { 2 };
    format!(
        "n={} r={} e={} s={} d={} l={} h={}",
        c.page_count(),
        c.ref_count(),
        e,
        c.synced_page().map_or("-".into(), |p| p.to_string()),
        join(dirty),
        join(c.lru_order()),
        join(c.resident_pages())
    )
}

/// The harness's xStress: spill (make clean) unless the page number is a
/// multiple of 5, which refuses with SQLITE_BUSY.
fn stress(c: &mut Cache, id: PageId) -> String {
    let pgno = c.page(id).pgno();
    if pgno % 5 == 0 {
        format!("busy{pgno}")
    } else {
        c.make_clean(id);
        format!("spill{pgno}")
    }
}

/// Remove reference number `i` (as C's `forget(i)`: the last one moves
/// into its place).
fn take_ref(refs: &mut Vec<PageId>, c: &Cache, pgno: Pgno, i: usize) -> PageId {
    assert_eq!(c.page(refs[i]).pgno(), pgno, "reference {i}");
    refs.swap_remove(i)
}

fn find_ref(refs: &[PageId], c: &Cache, pgno: Pgno) -> PageId {
    *refs
        .iter()
        .find(|&&r| c.page(r).pgno() == pgno)
        .unwrap_or_else(|| panic!("no reference to page {pgno}"))
}

#[test]
fn page_cache_matches_c() {
    let text = std::fs::read_to_string(data_path("pcache.txt"))
        .expect("tests/data/pcache.txt; run tools/golden/run_amalgamation.sh");
    let mut m = Mismatches::default();
    let mut cache: Option<Cache> = None;
    let mut refs: Vec<PageId> = Vec::new();
    let mut diverged = false;
    for (ln, line) in text.lines().enumerate() {
        if let Some(h) = line.strip_prefix("# ") {
            let v: Vec<usize> = h.split(' ').map(|x| x.parse().unwrap()).collect();
            refs.clear();
            cache = Some(Cache::open(v[1], v[2], v[0] == 1).unwrap());
            diverged = false;
            continue;
        }
        if diverged {
            continue;
        }
        let c = cache.as_mut().expect("scenario header");
        if std::env::var("PCACHE_TRACE").is_ok() {
            eprintln!("{}: {line}\n      {}", ln + 1, state(c));
        }
        let f: Vec<&str> = line.split('\t').collect();
        let op: Vec<&str> = f[0].split(' ').collect();
        let (want_res, want_state) = (f[1], f[2]);
        let num = |s: &str| s.parse::<i64>().unwrap();
        let res: String = match (op[0], f[1]) {
            (_, "none") => "none".into(),
            ("fetch", _) => {
                let pgno = num(op[1]) as Pgno;
                let create = op[2] == "1";
                let mut note = String::new();
                let mut got = c.fetch(pgno, create);
                if got.is_none() && create {
                    // sqlite3PcacheFetchStress: eCreate is checked once,
                    // before the spill.
                    got = if c.stress_allowed() {
                        if let Some(victim) = c.stress_candidate() {
                            note = stress(c, victim);
                        }
                        c.fetch_after_stress(pgno).ok()
                    } else {
                        None
                    };
                    if got.is_none() {
                        let s = if note.is_empty() {
                            String::new()
                        } else {
                            format!("/{note}")
                        };
                        let r = format!("nomem{s}");
                        let ok = r == want_res && state(c) == want_state;
                        m.check(ok, || {
                            format!("line {}: {line}\n   rust: {r}\t{}", ln + 1, state(c))
                        });
                        diverged |= !ok;
                        continue;
                    }
                }
                match got {
                    None => "miss".into(),
                    Some(id) => {
                        let id = c.fetch_finish(id);
                        let fresh = !c.page(id).pager_init;
                        c.page_mut(id).pager_init = true;
                        refs.push(id);
                        let s = if note.is_empty() {
                            String::new()
                        } else {
                            format!("/{note}")
                        };
                        format!("{}{s}", if fresh { "new" } else { "hit" })
                    }
                }
            }
            ("release", _) => {
                let id = take_ref(&mut refs, c, num(op[1]) as Pgno, num(op[2]) as usize);
                c.release(id);
                "ok".into()
            }
            ("ref", _) => {
                let id = refs[num(op[2]) as usize];
                assert_eq!(c.page(id).pgno(), num(op[1]) as Pgno);
                c.add_ref(id);
                refs.push(id);
                "ok".into()
            }
            ("dirty", _) => {
                c.make_dirty(find_ref(&refs, c, num(op[1]) as Pgno));
                "ok".into()
            }
            ("clean", _) => {
                c.make_clean(find_ref(&refs, c, num(op[1]) as Pgno));
                "ok".into()
            }
            ("needsync", _) | ("dontwrite", _) => {
                let id = find_ref(&refs, c, num(op[1]) as Pgno);
                let bit = if op[0] == "needsync" {
                    flags::NEED_SYNC
                } else {
                    flags::DONT_WRITE
                };
                let fl = c.page(id).flags() | bit;
                c.set_flags(id, fl);
                "ok".into()
            }
            ("drop", _) => {
                let id = take_ref(&mut refs, c, num(op[1]) as Pgno, num(op[2]) as usize);
                c.drop_page(id);
                "ok".into()
            }
            ("move", _) => {
                let id = find_ref(&refs, c, num(op[1]) as Pgno);
                c.move_page(id, num(op[2]) as Pgno);
                "ok".into()
            }
            ("truncate", _) => {
                c.truncate(num(op[1]) as Pgno);
                "ok".into()
            }
            ("cleanall", _) => {
                c.clean_all();
                "ok".into()
            }
            ("clearwritable", _) => {
                c.clear_writable();
                "ok".into()
            }
            ("clearsync", _) => {
                c.clear_sync_flags();
                "ok".into()
            }
            ("cachesize", _) => {
                c.set_cache_size(num(op[1]) as i32);
                c.cache_size().to_string()
            }
            ("spillsize", _) => c.set_spill_size(num(op[1]) as i32).to_string(),
            ("shrink", _) => {
                c.shrink();
                "ok".into()
            }
            ("releaseall", _) => {
                for id in refs.drain(..) {
                    c.release(id);
                }
                "ok".into()
            }
            ("pagesize", _) => match c.set_page_size(num(op[1]) as usize) {
                Ok(()) => "0".into(),
                Err(_) => "7".into(),
            },
            ("dirtylist", _) => {
                let v: Vec<String> = c
                    .dirty_list()
                    .iter()
                    .map(|&i| c.page(i).pgno().to_string())
                    .collect();
                if v.is_empty() {
                    "-".into()
                } else {
                    v.join(",")
                }
            }
            ("percent", _) => c.percent_dirty().to_string(),
            (o, _) => panic!("unknown op {o}"),
        };
        let st = state(c);
        let ok = res == want_res && st == want_state;
        m.check(ok, || {
            format!("line {}: {line}\n   rust: {res}\t{st}", ln + 1)
        });
        if !ok {
            diverged = true;
        }
    }
    m.finish("page cache");
}
